//! Attaching a terminal to a session.
//!
//! Direct mode is deliberately dumb: the outer terminal goes into raw mode and its bytes are
//! forwarded in order, unchanged. Nothing is decoded into text and re-encoded, nothing is
//! normalised, no line endings are rewritten and no status bar is installed. When an application
//! turns mouse reporting on, the outer terminal produces those events and they are forwarded; when
//! it turns it off, the terminal's own scrollback behaves normally again.
//!
//! Before any of that the restoration guard is armed, because the terminal must come back even if
//! this process is killed outright. See [`crate::terminal`].

use kr_client::error::HostWord;
use kr_client::retry::{Attempts, Failure, Recovery, RequestClass};
use kr_client::shown;
use kr_client::shown::Shown;
use std::io::Read as _;
use std::process::{Command, Stdio};

use crate::bridge::link::Link;
use kr_protocol::attachment::{
    AttachMode, AttachmentCapability, SessionAttachParams, SessionAttachResult, SessionDetachParams,
};
use kr_protocol::envelope::ActionTarget;
use kr_protocol::error::ErrorCode;
use kr_protocol::hello::{PACKAGE_VERSION, PackageVersion};
use kr_protocol::ids::{ActionId, AttachmentId, SessionEpoch, SessionId};
use kr_protocol::input::{InputAcquireParams, InputAcquireResult};
use kr_protocol::local::LocalBuild;
use kr_protocol::method::Method;
use kr_protocol::recovery::{EventStream, EventsSubscribeParams};
use kr_protocol::scalars::{CanonicalSet, Nullable};
use kr_protocol::session::{Dimensions, DisplayNumber};
use kr_protocol::worker::WorkerDescriptor;

use crate::error::{CliError, Result};
use crate::terminal::{ControllingTerminal, KeyboardState, SavedModes};

/// The byte that tells the guard the terminal has already been restored.
pub const GUARD_RELEASE: u8 = b'R';

/// The byte that introduces the keyboard state the guard is to restore, followed by a line.
///
/// It reaches the guard after it is already armed, because the state can only be read by changing
/// the terminal, and nothing may change the terminal before something is holding what it had.
pub const GUARD_KEYBOARD: u8 = b'K';

/// The byte that introduces the mouse, cursor and paste modes the guard is to restore.
///
/// It arrives with the keyboard state and for the same reason: the values are read by asking the
/// terminal, which is itself a change to it, so nothing can be handed over before the guard is
/// armed. A guard that never hears them puts each mode into its documented default, which is what a
/// terminal that answered nothing is owed.
pub const GUARD_MODES: u8 = b'M';

/// The byte that tells the guard this attachment is about to begin forwarding.
///
/// From that moment the session can change the terminal's keyboard protocols, so the guard owes
/// them back however this attachment ends. It is told before the first byte is forwarded, because a
/// guard that learned it afterwards would have a window in which the terminal was changed and
/// nothing was going to put it back.
pub const GUARD_BEGIN: u8 = b'B';

/// The byte a guard sends once it is holding the terminal's state, and again once it has been told
/// that forwarding is beginning.
pub const GUARD_READY: u8 = b'A';

/// How long the attach process waits for its guard to report that it is armed.
///
/// A guard that is no longer there needs no deadline: its end of the report pipe closes with it, so
/// the read ends at once and the status says how it went. This bounds the other case, a guard that
/// is running and has not answered, and it is set above what starting one actually costs rather
/// than above what the guard does after it has started.
///
/// What it costs, measured. From starting a guard to its byte arriving: 3 to 5 milliseconds for one
/// that has been run before, once reaching 3.1 seconds in forty rounds on a loaded machine, and
/// 0.34 to 3.3 seconds for the **first** run of a newly written copy. Measured again with the spawn
/// separated from the wait, which is the part this bounds: the spawn takes 1 to 5 milliseconds and
/// a first run's wait takes 0.15 to 1.7 seconds, so what a first run costs is spent waiting rather
/// than starting. The likeliest reading of a first run costing more at all is the operating system
/// checking a binary it has not seen before, once, and remembering it afterwards, which would make
/// it every first attach after an install or an upgrade; what is measured is the cost, not the
/// reason for it.
///
/// Two seconds sat inside those readings. The bound is a minute: clear of every one of them by more
/// than an order of magnitude, and still a bound, because a guard that is alive and silent for a
/// minute is not going to answer.
pub const GUARD_ARM_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// How long a report about a guard whose report pipe has closed tries to collect its exit status.
///
/// The pipe closes with the guard's descriptors, a little before the guard can be waited for: the
/// operating system releases the rest of the process in between. That is usually microseconds, and
/// on a loaded machine it can be milliseconds. The bound is for a guard with no status to give, one
/// that closed its end and went on running or that the system is slow to finish; the report then
/// says there was none.
const GUARD_DEPARTURE_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// The out-of-process restoration guard.
///
/// It holds the saved terminal state and a handle on the terminal, in a process this one does not
/// control. If this process dies the pipe closes and the guard restores; if this process finishes
/// properly it restores first and releases the guard.
#[derive(Debug)]
pub struct RestorationGuard {
    child: std::process::Child,
    release: Option<std::io::PipeWriter>,
    /// The pipe the guard confirms on: once when it is armed, and once for each thing it is asked
    /// to do to the terminal on this attachment's behalf.
    confirmations: Option<std::io::PipeReader>,
}

impl RestorationGuard {
    /// Arms a guard for this terminal.
    ///
    /// The guard is started before the terminal is touched and **confirms** that it is holding the
    /// state before this call returns. Returning before that confirmation would leave a window in
    /// which the terminal was raw and nothing could put it back.
    ///
    /// # Errors
    ///
    /// Returns an error when the guard cannot be started or does not confirm.
    pub fn arm(
        program: &std::path::Path,
        terminal: &ControllingTerminal,
        saved: &SavedModes,
    ) -> Result<Self> {
        // The guard writes to the terminal through its standard output, so it is given the
        // terminal's output handle; on Windows the input handle takes no written bytes.
        let handle = terminal.output().try_clone().map_err(|error| {
            CliError::Terminal(shown!("duplicate the terminal: {}", Shown::io(&error)))
        })?;
        Self::arm_on_handle(program, handle, saved)
    }

    /// Arms a guard on an open terminal: starts it, waits for its readiness, and stops it when
    /// there is none.
    ///
    /// All of arming is here rather than in [`RestorationGuard::arm`], which only opens the
    /// terminal, because the order matters in a way a test has to be able to reach:
    /// [`RestorationGuard::start`] must have returned, releasing this process's copy of the report
    /// pipe's write end, before anything waits on that pipe.
    fn arm_on_handle(
        program: &std::path::Path,
        terminal: std::fs::File,
        saved: &SavedModes,
    ) -> Result<Self> {
        let mut guard = Self::start(program, terminal, saved)?;
        // The readiness byte. A guard that never sends it is stopped rather than trusted, because
        // the whole point of it is to be holding the state before the terminal changes.
        if let Err(silence) = guard.confirmed() {
            let _ = guard.child.kill();
            let _ = guard.child.wait();
            return Err(CliError::Terminal(shown!(
                "the restoration guard did not report that it was holding the terminal: {}",
                silence
            )));
        }
        Ok(guard)
    }

    /// Starts a guard on a terminal and keeps the ends of its pipes this process needs.
    ///
    /// The `Command` is dropped as soon as the guard is running, and that is load-bearing rather
    /// than tidiness: it is holding this process's copy of the write end of the report pipe, and
    /// while it holds it a guard that has died leaves a pipe that never reaches its end. The read
    /// would then wait out the whole deadline and report a guard that was still running, of a guard
    /// that had already gone.
    fn start(
        program: &std::path::Path,
        terminal: std::fs::File,
        saved: &SavedModes,
    ) -> Result<Self> {
        let (reader, writer) = std::io::pipe().map_err(|error| {
            CliError::Terminal(shown!("create the guard's pipe: {}", Shown::io(&error)))
        })?;
        let (ready_reader, ready_writer) = std::io::pipe().map_err(|error| {
            CliError::Terminal(shown!("create the guard's pipe: {}", Shown::io(&error)))
        })?;
        let mut command = detached(program);
        command
            .arg("--modes")
            .arg(saved.encode())
            .stdin(Stdio::from(reader))
            .stdout(Stdio::from(terminal))
            .stderr(Stdio::from(ready_writer));
        let child = command.spawn().map_err(|error| {
            CliError::Terminal(shown!("start the restoration guard: {}", Shown::io(&error)))
        })?;
        drop(command);
        Ok(Self {
            child,
            release: Some(writer),
            confirmations: Some(ready_reader),
        })
    }

    /// Waits for the guard's next confirmation, and says what happened when there is not one.
    ///
    /// The read happens on a thread because a blocking read for a byte that is not coming would
    /// outlast any deadline this could set. A guard that has left needs no deadline at all: its end
    /// of this pipe closes with it, so the read ends at once and the status says how it went.
    ///
    /// The four ways this can fail are four different faults - a guard that could not start, one
    /// that died holding the terminal, one that is answering something else, and one that is merely
    /// slow - and the caller reports whichever it was rather than one sentence for all of them.
    fn confirmed(&mut self) -> std::result::Result<(), Shown> {
        let Some(reader) = self.confirmations.take() else {
            return Err(Shown::said("its side of the report pipe is already closed"));
        };
        let answer = std::thread::spawn(move || {
            let mut byte = [0_u8; 1];
            let mut reader = reader;
            let read = reader.read(&mut byte);
            (reader, read.map(|count| (count, byte[0])))
        });
        let started = std::time::Instant::now();
        let deadline = started + GUARD_ARM_TIMEOUT;
        while !answer.is_finished() {
            // A guard that has died ends this wait without a clock: its end of the pipe closes with
            // it, the read above returns nothing, and the answer below says it ended. What the
            // deadline bounds is the other case, a guard that is running and has not answered.
            if std::time::Instant::now() >= deadline {
                return Err(shown!(
                    "it was still running and had not answered after {} ms",
                    started.elapsed().as_millis()
                ));
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let Ok((reader, read)) = answer.join() else {
            return Err(Shown::said("the thread reading its report failed"));
        };
        self.confirmations = Some(reader);
        match read {
            Ok((1, byte)) if byte == GUARD_READY => Ok(()),
            Ok((1, byte)) => Err(shown!(
                "it answered byte {} rather than its readiness after {} ms",
                byte,
                started.elapsed().as_millis()
            )),
            // No byte means its end of this pipe is closed, which means the process is gone.
            Ok(_) => Err(shown!(
                "it ended without answering after {} ms{}",
                started.elapsed().as_millis(),
                self.departure()
            )),
            Err(error) => Err(shown!(
                "reading its report failed after {} ms: {}",
                started.elapsed().as_millis(),
                Shown::io(&error)
            )),
        }
    }

    /// How the guard went, for a report about a guard that is no longer answering.
    ///
    /// The guard's end of the report pipe closes before its exit status is there to collect, so a
    /// single look can find a guard that has gone and still has no status. This looks until the
    /// status is there, for at most [`GUARD_DEPARTURE_WAIT`], and says so when it never is.
    fn departure(&mut self) -> Shown {
        let deadline = std::time::Instant::now() + GUARD_DEPARTURE_WAIT;
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => return shown!(" ({})", status),
                Ok(None) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                Ok(None) => {
                    return shown!(
                        " (no status to collect after {} ms)",
                        GUARD_DEPARTURE_WAIT.as_millis()
                    );
                }
                Err(error) => {
                    return shown!(" (its status could not be read: {})", Shown::io(&error));
                }
            }
        }
    }

    /// Tells the guard that this attachment is about to begin forwarding.
    ///
    /// It returns once the guard has recorded it, so forwarding begins after something that
    /// outlives this process owes the keyboard protocols back, and not before.
    ///
    /// # Errors
    ///
    /// Returns an error when the guard does not confirm.
    pub fn begin_keyboard(&mut self) -> Result<()> {
        use std::io::Write as _;

        let Some(writer) = self.release.as_mut() else {
            return Err(CliError::Terminal(Shown::said(
                "the restoration guard is no longer listening",
            )));
        };
        if writer.write_all(&[GUARD_BEGIN, b'\n']).is_err() || writer.flush().is_err() {
            return Err(CliError::Terminal(Shown::said(
                "the restoration guard could not be asked to hold the keyboard state",
            )));
        }
        self.confirmed().map_err(|silence| {
            CliError::Terminal(shown!(
                "the restoration guard did not report that it was holding the keyboard state: \
                 {}",
                silence
            ))
        })
    }

    /// Tells the guard what keyboard protocols this terminal had before the attachment began.
    ///
    /// The guard is armed before anything touches the terminal, and reading this state is itself a
    /// change to it, so the answer arrives here rather than as a starting argument. It is what the
    /// guard writes on its way out, as a state rather than as a stack operation. A guard that never
    /// hears it writes nothing of it, which is what a terminal that was never asked gets.
    pub fn learn_keyboard(&mut self, keyboard: &KeyboardState) {
        self.tell(GUARD_KEYBOARD, &keyboard.encode());
    }

    /// Tells the guard which mouse modes, cursor visibility and paste state this terminal had.
    ///
    /// The same moment and the same reason as [`Self::learn_keyboard`]: reading them is a change to
    /// the terminal, so the guard is armed first and told afterwards. What it writes on its way out
    /// is these values over the documented defaults, so a person whose mouse reporting was on when
    /// the attachment arrived has it back even if this process is killed outright.
    pub fn learn_modes(&mut self, modes: &crate::terminal::ScreenModes) {
        self.tell(GUARD_MODES, &modes.encode());
    }

    /// Sends the guard one line of state.
    fn tell(&mut self, kind: u8, state: &str) {
        use std::io::Write as _;

        if let Some(writer) = self.release.as_mut() {
            let mut line = vec![kind];
            line.extend_from_slice(state.as_bytes());
            line.push(b'\n');
            let _ = writer.write_all(&line);
            let _ = writer.flush();
        }
    }

    /// Releases the guard after the caller has restored the terminal's modes itself.
    ///
    /// The keyboard protocols are still the guard's to write back, so it does that on its way out.
    /// This waits for it to finish, which is what keeps the two halves of the restoration in
    /// order.
    pub fn release(mut self) {
        use std::io::Write as _;

        if let Some(mut writer) = self.release.take() {
            let _ = writer.write_all(&[GUARD_RELEASE]);
            let _ = writer.flush();
        }
        let _ = self.child.wait();
    }

    /// Hands the terminal back to the guard, which restores every part of it.
    ///
    /// For the caller whose own restoration failed, or never happened. Releasing tells the guard
    /// the modes are already back and only the keyboard is owed; this says nothing of the kind, so
    /// the guard puts back the modes, the screen modes and the keyboard, and this waits for it.
    pub fn hand_back(mut self) {
        // Closing the pipe is what the guard reads as the attach process being gone, which is the
        // case it exists for.
        self.release = None;
        let _ = self.child.wait();
    }
}

#[cfg(unix)]
fn detached(program: &std::path::Path) -> Command {
    use std::os::unix::process::CommandExt as _;

    // The guard gets its own process group, so a signal aimed at this command's group — the one a
    // shell sends on Ctrl-C, or on the pipeline's exit — does not reach it. It keeps the
    // controlling terminal, because restoring that terminal is its whole purpose; it ignores the
    // background-write signal rather than being stopped by it.
    let mut command = Command::new(program);
    command.process_group(0);
    command
}

#[cfg(not(unix))]
fn detached(program: &std::path::Path) -> Command {
    Command::new(program)
}

/// A terminal attached to a session.
pub struct Attachment {
    /// The attachment the worker allocated.
    pub attachment_id: AttachmentId,
    /// The input lease, once it has been taken.
    pub lease: Option<InputAcquireResult>,
    /// What the worker said about the attachment.
    pub result: SessionAttachResult,
}

/// Attaches a terminal to a session and takes its input lease.
///
/// Implicit acquisition is available here because this is the local operating-system path: the
/// worker authenticated the caller by peer credentials. A network client cannot assert that.
///
/// `declaration` is the terminal's own statement of what it is, which `--no-probe` withholds by
/// passing none.
///
/// # Errors
///
/// Returns the host's refusal, or a transport failure.
pub async fn attach(
    client: &mut impl Link,
    attaching: &Attaching,
    dimensions: Dimensions,
    claim_geometry: bool,
    declaration: Option<&str>,
) -> Result<Attachment> {
    let mut requested = CanonicalSet::new();
    requested.insert(AttachmentCapability::ObserveTerminal);
    requested.insert(AttachmentCapability::Input);
    if claim_geometry {
        requested.insert(AttachmentCapability::Geometry);
    }
    let params = SessionAttachParams {
        session_id: attaching.session_id,
        mode: AttachMode::Terminal,
        claim_geometry,
        dimensions: Nullable::some(dimensions),
        // The terminal's own declaration of what it is. `--no-probe` withholds it, and the session
        // uses the conservative profile instead of one this terminal has not been asked to
        // confirm.
        terminal_profile_id: Nullable(declaration.map(str::to_owned)),
        requested,
    };
    let result: SessionAttachResult =
        call(client, Method::SessionAttach, attaching.target(), &params).await?;
    let attachment_id = result.attachment.attachment_id;
    // Implicit acquisition, because this is the local operating-system path: the worker
    // authenticated the caller by peer credentials. A network client cannot assert that, and the
    // lease is taken here so the first keystroke does not have to wait for a second exchange.
    //
    // A host that will not let this terminal type is not a failed attach. Section 8 has the host
    // check that a controller can supply the encoding the application reads, and a terminal nobody
    // was allowed to ask about cannot be shown to: the attachment stands, it watches, and the
    // caller is told which of the two it got.
    let lease = match call::<_, InputAcquireResult>(
        client,
        Method::InputAcquire,
        attaching.target(),
        &InputAcquireParams {
            session_id: attaching.session_id,
            attachment_id,
            expected_epoch: Nullable::null(),
        },
    )
    .await
    {
        Ok(lease) => Some(lease),
        Err(CliError::Refused(error))
            if error.code == kr_protocol::error::ErrorCode::InputIncompatible =>
        {
            None
        }
        Err(error) => return Err(error),
    };
    Ok(Attachment {
        attachment_id,
        lease,
        result,
    })
}

/// Refuses a worker whose screens this build cannot be sure to read, before the session is asked
/// for anything.
///
/// A worker outlives an upgrade, so this command can meet a worker of an earlier build, or of a
/// later one. It reads a worker's screens when the worker states, in its answer to the hello, a
/// build whose protocol version shares this build's compatibility level
/// ([`PackageVersion::shares_frames_with`]). A worker that states no build is of a build before
/// that statement. Attaching to either of the others would claim the session's size and its input
/// lease, and then wait on screens this command cannot draw.
///
/// # Errors
///
/// Returns `UNSUPPORTED_SCHEMA`, a refused request, naming both builds, both protocol versions and
/// what to do.
pub fn check_build(stated: Option<&LocalBuild>, display: DisplayNumber) -> Result<()> {
    let worker = match stated {
        Some(build) if build.protocol_version.shares_frames_with(PACKAGE_VERSION) => {
            return Ok(());
        }
        Some(build) => shown!(
            "session {} runs on {} with protocol {}",
            display.get(),
            crate::shown::build_name(&build.build_id),
            version(build.protocol_version)
        ),
        None => shown!(
            "session {} runs on a worker of an earlier build, which does not state its build or \
             its protocol version",
            display.get()
        ),
    };
    Err(CliError::Refused(kr_client::error::refusal(
        ErrorCode::UnsupportedSchema,
        shown!(
            "{}, and this is {} with protocol {}: this kr cannot show a session whose worker \
             speaks another protocol version. Close the session with `kr close {}`, or attach \
             with a kr of the worker's build",
            worker,
            crate::shown::build_name(&crate::build_id()),
            version(PACKAGE_VERSION),
            display.get()
        ),
    )))
}

/// A protocol package version, as a refusal says it.
fn version(version: PackageVersion) -> Shown {
    shown!("{}.{}.{}", version.major, version.minor, version.patch)
}

/// Takes the session's size ownership for this attachment.
///
/// # Errors
///
/// Returns the host's refusal, or a transport failure.
pub async fn take_geometry(
    client: &mut impl Link,
    attaching: &Attaching,
    attachment_id: AttachmentId,
    expected_epoch: kr_protocol::ids::GeometryEpoch,
) -> Result<kr_protocol::attachment::GeometryResult> {
    call(
        client,
        Method::TerminalGeometryTransfer,
        attaching.target(),
        &kr_protocol::attachment::TerminalGeometryTransferParams {
            attachment_id,
            expected_geometry_epoch: expected_epoch,
        },
    )
    .await
}

/// Reports this terminal's new size to the session.
///
/// # Errors
///
/// Returns the host's refusal, or a transport failure.
pub async fn resize(
    client: &mut impl Link,
    attaching: &Attaching,
    params: &kr_protocol::attachment::TerminalResizeParams,
) -> Result<kr_protocol::attachment::GeometryResult> {
    call(client, Method::TerminalResize, attaching.target(), params).await
}

/// Returns the guard executable of this command's own release, which sits beside this one.
///
/// The guard reads the terminal state this command writes, so it has to be of the same release,
/// never the one an update has made current since this command started.
#[must_use]
pub fn guard_program() -> std::path::PathBuf {
    kr_ipc::install::this_process().map_or_else(
        |_| std::path::PathBuf::from("kr-attach-guard"),
        |running| running.own(kr_ipc::install::Program::AttachGuard),
    )
}

/// The variable the integration exports for the command it is about to run.
///
/// One accepted line, one value, set by the shell's own bridge script for that command and for
/// nothing else. It is how `kr detach` with no attachment named says which line it belongs to.
pub const DETACH_TOKEN_VARIABLE: &str = "KR_DETACH_TOKEN";

/// Detaches an attachment of a session.
///
/// `None` presents the capability the line this process runs from was given, which is what
/// `kr detach` inside a root shell means. The host answers from that capability alone, or refuses
/// with `AMBIGUOUS_ATTACHMENT`; this command never picks an attachment itself.
///
/// # Errors
///
/// Returns the host's refusal, or a transport failure.
pub async fn detach_attachment(
    client: &mut impl Link,
    descriptor: &WorkerDescriptor,
    attachment_id: Option<AttachmentId>,
) -> Result<kr_protocol::attachment::SessionDetachResult> {
    call(
        client,
        Method::SessionDetach,
        target(descriptor),
        &SessionDetachParams {
            attachment_id: Nullable(attachment_id),
            // The capability the line this process runs from was given, where there is one. It is
            // what a request that names no attachment is answered from.
            line_token: Nullable(
                attachment_id
                    .is_none()
                    .then(|| std::env::var(DETACH_TOKEN_VARIABLE).ok())
                    .flatten()
                    .filter(|token| !token.is_empty()),
            ),
            after_input: None,
            fenced_report: false,
        },
    )
    .await
}

/// Subscribes an attachment to the session's output.
///
/// A session that refuses for now has changed nothing, and the subscription is a read, so it is
/// asked for again by the shared retry policy: after the pause the policy gives, and for as many
/// times as it gives. The session's definite word, and an answer that cannot say what became of the
/// request, end the attachment at once.
///
/// # Errors
///
/// Returns the host's refusal, or a transport failure.
pub async fn subscribe(
    client: &mut impl Link,
    session_id: SessionId,
    attachment_id: AttachmentId,
    from_cursor: Option<u64>,
) -> Result<()> {
    let mut streams = CanonicalSet::new();
    streams.insert(EventStream::Output);
    streams.insert(EventStream::SessionState);
    let params = EventsSubscribeParams {
        session_id,
        attachment_id,
        streams,
        from_cursor: Nullable(from_cursor.map(kr_protocol::scalars::U64::new)),
    };
    let mut attempts = Attempts::new();
    loop {
        let Err(refused) = client.request(Method::EventsSubscribe, &params).await? else {
            return Ok(());
        };
        if HostWord::of(refused.code) == HostWord::Transient
            && let Recovery::Retry { delay } = attempts
                .decide(Failure::new(refused.code), RequestClass::IdempotentRead)
                .recovery
        {
            tokio::time::sleep(delay).await;
            continue;
        }
        return Err(CliError::Refused(refused));
    }
}

/// What makes a console that reports its keys as records spell them itself.
///
/// The records of a console go to the session as they are, and the session spells them as its
/// terminal asked for. A session whose application has negotiated a keyboard encoding that its
/// spelling of records cannot express refuses them, and the attachment then turns to this: the
/// console's own virtual-terminal input, which spells the keys as a terminal would and which the
/// reader hands on as bytes from then on. The command spells nothing in either case.
///
/// The reader makes the change itself, between two of its reads. Every record it read before is
/// already on its way as the record it is, none is read or turned into bytes after, and the bytes
/// are read only once the console has been asked.
pub struct InputSwitch {
    /// Asks the console to spell its keys, and writes it what that input needs.
    ask: std::sync::Arc<dyn Fn() -> Result<()> + Send + Sync>,
    /// Asks the console to report its keys as records again.
    give_back: std::sync::Arc<dyn Fn() -> Result<()> + Send + Sync>,
    /// Why the console spells its keys, when it does.
    why: std::sync::Mutex<Spelled>,
    /// The reader, once one that can make the change is running.
    #[cfg(any(not(unix), test))]
    reader: std::sync::Mutex<Option<ReaderLine>>,
}

/// Why a console spells its keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Spelled {
    /// It does not: the reader hands on its records.
    Not,
    /// The session's application has bracketed paste on, and a console that reports records gives
    /// the paste no boundaries. The console reports records again when the application stops.
    ForPaste,
    /// The session refused the records. The console goes on spelling for good.
    ForRefusal,
}

impl InputSwitch {
    /// A switch that asks the console to spell its keys with `ask`, and to report them as records
    /// again with `give_back`.
    ///
    /// `entered` is what the console is written once it spells its keys, at every entry into that
    /// input, whichever of the two reasons asked for it. It runs in the same step as `ask`, before
    /// anything else is written to the console, and a console it fails on is given its records back:
    /// the switch never reports a spelling whose write did not go through.
    #[must_use]
    pub fn new(
        ask: impl Fn() -> Result<()> + Send + Sync + 'static,
        give_back: impl Fn() -> Result<()> + Send + Sync + 'static,
        entered: impl Fn() -> Result<()> + Send + Sync + 'static,
    ) -> Self {
        let give_back: std::sync::Arc<dyn Fn() -> Result<()> + Send + Sync> =
            std::sync::Arc::new(give_back);
        let spell_and_write = {
            let give_back = std::sync::Arc::clone(&give_back);
            move || {
                ask()?;
                if let Err(error) = entered() {
                    let _ = give_back();
                    return Err(error);
                }
                Ok(())
            }
        };
        Self {
            ask: std::sync::Arc::new(spell_and_write),
            give_back,
            why: std::sync::Mutex::new(Spelled::Not),
            #[cfg(any(not(unix), test))]
            reader: std::sync::Mutex::new(None),
        }
    }

    /// Asks the console to spell its keys because the session refused the records, and from then
    /// on the reader hands on bytes. The console is not given the records back.
    ///
    /// # Errors
    ///
    /// Returns why the console would not, and the reader goes on handing on records, or that the
    /// reader did not answer. A reader that did not answer in the two waits may still make the
    /// change afterwards: the next call settles that request before it decides anything.
    pub fn engage(&self) -> Result<()> {
        let mut why = self
            .why
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.settle(&mut why)?;
        // A console that already spells its keys is not asked again.
        if *why == Spelled::Not {
            self.ask_the_console(true, Spelled::ForRefusal)?;
        }
        *why = Spelled::ForRefusal;
        Ok(())
    }

    /// Has the console spell its keys while the application has bracketed paste on, and report
    /// them as records again when it has not. A console that spells because the session refused
    /// the records goes on spelling.
    ///
    /// # Errors
    ///
    /// Returns why the console would not, which leaves it as it was, or that the reader did not
    /// answer. A reader that did not answer in the two waits may still make the change afterwards:
    /// the next call settles that request before it decides what to ask.
    pub fn follow_paste(&self, wanted: bool) -> Result<()> {
        let mut why = self
            .why
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.settle(&mut why)?;
        match (*why, wanted) {
            (Spelled::Not, true) => {
                self.ask_the_console(true, Spelled::ForPaste)?;
                *why = Spelled::ForPaste;
            }
            (Spelled::ForPaste, false) => {
                self.ask_the_console(false, Spelled::Not)?;
                *why = Spelled::Not;
            }
            _ => {}
        }
        Ok(())
    }

    /// Asks the console to spell its keys (`spell`) or to report records again, through the reader
    /// where there is one, which makes the change between two of its reads. `becomes` is what
    /// `why` says once the change is made.
    fn ask_the_console(&self, spell: bool, becomes: Spelled) -> Result<()> {
        #[cfg(any(not(unix), test))]
        if let Some(line) = self
            .reader
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_mut()
        {
            return line.ask_the_reader(spell, becomes);
        }
        #[cfg(not(any(not(unix), test)))]
        let _ = becomes;
        if spell {
            (self.ask)()
        } else {
            (self.give_back)()
        }
    }

    /// Learns what became of a request the reader had begun on and the switch gave up waiting for,
    /// before another change is decided: the reader may have made the change since, so that the
    /// console no longer stands as `why` says. Fails while the reader has not answered it yet, and
    /// nothing is decided then.
    fn settle(&self, why: &mut Spelled) -> Result<()> {
        #[cfg(any(not(unix), test))]
        if let Some(line) = self
            .reader
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_mut()
            && let Some(becomes) = line.settle()?
        {
            *why = becomes;
        }
        #[cfg(not(any(not(unix), test)))]
        let _ = why;
        Ok(())
    }
}

/// How long a switch waits for the reader to make it. The reader answers between two of its reads,
/// so a wait that long means the reader is gone.
#[cfg(all(not(unix), not(test)))]
const READER_ANSWER_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// The same, short enough for a case to wait out.
#[cfg(test)]
const READER_ANSWER_WAIT: std::time::Duration = std::time::Duration::from_millis(300);

/// How many reads in a row the reader makes of a console that has input before it hears a request
/// that has been waiting, so that a console that never stops having input cannot keep one from
/// being heard.
#[cfg(any(not(unix), test))]
const READS_BEFORE_A_REQUEST: u32 = 4;

/// How many reads of text the reader makes to take what the console holds before it gives the
/// console's keys back as records. A console that has more than that is not given them back yet,
/// so that the answer does not wait on a flood.
#[cfg(any(not(unix), test))]
const DRAINS_BEFORE_THE_CHANGE_WAITS: u32 = 16;

/// Where a request of the switch is, shared by the switch and the reader.
#[cfg(any(not(unix), test))]
mod request {
    /// Nothing is asked.
    pub const IDLE: u8 = 0;
    /// The switch has asked and the reader has not begun.
    pub const PENDING: u8 = 1;
    /// The reader has begun, and answers.
    pub const TAKEN: u8 = 2;
    /// The switch gave up before the reader began, so the reader does not make the request.
    pub const WITHDRAWN: u8 = 3;
}

/// What the reader said of a request: the answer to the one that was made, nothing within the wait,
/// or that it has ended.
#[cfg(any(not(unix), test))]
enum Heard {
    Answer(Result<()>),
    Silence,
    Gone,
}

/// A request the reader had begun on when the switch gave up waiting for it.
#[cfg(any(not(unix), test))]
struct Late {
    /// The number the request was made with.
    number: u64,
    /// What the switch's reason is once the request has been made.
    becomes: Spelled,
}

/// The switch's end of its conversation with the reader.
///
/// Every request carries a number, and the reader names it in its answer, so that the answer to
/// one request is never taken for the answer to another.
#[cfg(any(not(unix), test))]
struct ReaderLine {
    /// Wakes the reader out of its wait for the console, so that it hears the request.
    wake: Box<dyn Fn() + Send + Sync>,
    /// What the reader answers with once it has asked the console, with the number of the request
    /// it answers.
    answers: std::sync::mpsc::Receiver<(u64, Result<()>)>,
    /// Where the request is.
    state: std::sync::Arc<std::sync::atomic::AtomicU8>,
    /// What the request is: to spell the keys, or to report them as records again.
    spell: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The number of the request that is made, which the reader answers by.
    number: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// The number of the request made last.
    last: u64,
    /// The request the reader had begun on when the switch stopped waiting, until it is answered.
    late: Option<Late>,
}

/// The reader that has ended did not answer.
#[cfg(any(not(unix), test))]
fn reader_is_gone() -> CliError {
    CliError::Terminal(shown!("the reader of the console's input did not answer"))
}

#[cfg(any(not(unix), test))]
impl ReaderLine {
    /// Has the reader ask the console, and returns what the console said.
    ///
    /// A request the reader has not begun on when the wait ends is withdrawn, so that it does not
    /// take effect after the attachment has been told it failed. One the reader is part way through
    /// is waited for: the console's answer is a call that returns. When that wait ends as well, the
    /// request stays outstanding, and [`Self::settle`] says what became of it before anything else
    /// is decided.
    fn ask_the_reader(&mut self, spell: bool, becomes: Spelled) -> Result<()> {
        use std::sync::atomic::Ordering::SeqCst;

        self.last += 1;
        let number = self.last;
        self.number.store(number, SeqCst);
        self.spell.store(spell, SeqCst);
        self.state.store(request::PENDING, SeqCst);
        (self.wake)();
        match self.answer_to(number) {
            Heard::Answer(answer) => answer,
            Heard::Gone => Err(reader_is_gone()),
            Heard::Silence => {
                if self
                    .state
                    .compare_exchange(request::PENDING, request::WITHDRAWN, SeqCst, SeqCst)
                    .is_ok()
                {
                    return Err(reader_is_gone());
                }
                match self.answer_to(number) {
                    Heard::Answer(answer) => answer,
                    Heard::Gone => Err(reader_is_gone()),
                    Heard::Silence => {
                        self.late = Some(Late { number, becomes });
                        Err(reader_is_gone())
                    }
                }
            }
        }
    }

    /// What the switch's reason is now that the reader has answered the request it gave up waiting
    /// for: `Some` when the reader made the change, `None` when there is nothing outstanding or
    /// the change was not made. Fails while the reader has not answered, and the request stays
    /// outstanding.
    fn settle(&mut self) -> Result<Option<Spelled>> {
        let Some(late) = self.late.take() else {
            return Ok(None);
        };
        match self.answer_to(late.number) {
            Heard::Answer(Ok(())) => Ok(Some(late.becomes)),
            Heard::Answer(Err(_)) => Ok(None),
            Heard::Silence => {
                self.late = Some(late);
                Err(reader_is_gone())
            }
            Heard::Gone => Err(reader_is_gone()),
        }
    }

    /// Waits for the answer to request `number`, and drops the answers of earlier ones.
    fn answer_to(&self, number: u64) -> Heard {
        let deadline = std::time::Instant::now() + READER_ANSWER_WAIT;
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            match self.answers.recv_timeout(left) {
                Ok((answered, answer)) if answered == number => return Heard::Answer(answer),
                Ok(_) => {}
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => return Heard::Silence,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Heard::Gone,
            }
        }
    }
}

/// The reader's end of that conversation.
#[cfg(any(not(unix), test))]
struct Switching {
    /// Asks the console to spell its keys.
    ask: std::sync::Arc<dyn Fn() -> Result<()> + Send + Sync>,
    /// Asks the console to report its keys as records again.
    give_back: std::sync::Arc<dyn Fn() -> Result<()> + Send + Sync>,
    /// Where the console's answer goes, with the number of the request it answers.
    answers: std::sync::mpsc::Sender<(u64, Result<()>)>,
    /// Where the request is.
    state: std::sync::Arc<std::sync::atomic::AtomicU8>,
    /// What the request is.
    spell: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The number of the request.
    number: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

/// What ended a wait of the reader.
#[cfg(any(not(unix), test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Woken {
    /// The stop was made.
    Stop,
    /// The console has input.
    Console,
    /// The switch asked the reader to ask the console.
    Asked,
    /// The bound the wait was given ran out with nothing else to wake it.
    TimedOut,
}

/// What one read of a console's records found, in the order it was reported.
#[cfg(any(not(unix), test))]
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum ConsoleRead {
    /// A run of key records.
    Keys(Vec<kr_term::win32::KeyRecord>),
    /// A mouse record.
    Mouse(crate::mouse::MouseRecord),
}

#[cfg(any(not(unix), test))]
impl std::fmt::Debug for ConsoleRead {
    /// Which kind it is and how many keys a run holds, never what: a read is what a person typed
    /// or did.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Keys(keys) => formatter
                .debug_struct("Keys")
                .field("count", &keys.len())
                .finish(),
            Self::Mouse(_) => formatter.debug_struct("Mouse").finish_non_exhaustive(),
        }
    }
}

/// A console, as the thread that reads it needs it.
#[cfg(any(not(unix), test))]
pub(crate) trait ConsoleInput {
    /// Waits until the stop is made, the console has input or the switch asks, and says which. The
    /// stop comes first; input the console holds comes before a request unless `requests_first`
    /// says the request has waited long enough. A wait that is given a bound ends when it runs
    /// out, and says [`Woken::TimedOut`].
    fn wait(&mut self, requests_first: bool, timeout: Option<std::time::Duration>)
    -> Result<Woken>;

    /// Reads the records the console has, in the order it reported them: the key records as the
    /// runs they came in, and each mouse record on its own.
    fn records(&mut self) -> Result<Vec<ConsoleRead>>;

    /// Hands over the first half of a character that was waiting for its second half, if there is
    /// one, with the records that came after it, so that they are counted with the records the
    /// switch drops.
    fn held(&mut self) -> Vec<kr_term::win32::KeyRecord>;

    /// Reads the text the console has spelled as UTF-8, without waiting for more: nothing when what
    /// the console holds makes no text, which it then takes off, or when what it made is the first
    /// half of a character that waits for its second. Nothing is not an empty console: more may be
    /// behind it, and [`Self::holds_input`] says whether it is.
    fn bytes(&mut self) -> std::io::Result<Vec<u8>>;

    /// Says whether the console still holds input that a read of its text has not taken, whatever
    /// that input is: a read that made no text may have passed over a batch of records and left
    /// others behind it.
    fn holds_input(&mut self) -> Result<bool>;

    /// Hands over the first half of a character that the reads of text ended with, when no second
    /// half came, as the replacement character a lone half is; nothing when no half is held.
    fn lone_half(&mut self) -> Vec<u8>;

    /// Reads the console's input mode and says whether it spells its keys itself, as the console
    /// says and not as the reader believes.
    fn keys_spelled(&mut self) -> Result<bool>;
}

/// How long the stop waits for the reader to end.
#[cfg(not(test))]
const STOP_WAIT: std::time::Duration = std::time::Duration::from_secs(1);

/// The same, short enough for a case to wait out.
#[cfg(test)]
const STOP_WAIT: std::time::Duration = std::time::Duration::from_millis(150);

/// How long the stop waits before it cancels the read of the console that a reader which has not
/// ended is blocked in.
#[cfg(all(not(unix), not(test)))]
const CANCEL_AFTER: std::time::Duration = std::time::Duration::from_millis(100);

/// The same, short enough for a case to wait out.
#[cfg(test)]
const CANCEL_AFTER: std::time::Duration = std::time::Duration::from_millis(10);

/// What the stop of a reader learned.
///
/// Only the reader of a Windows console learns anything. A Unix reader hands every key it reads to
/// the channel before it looks again, and the stop ends it before it returns, so there is nothing
/// to say; the one thread it leaves is the one inside a read of a terminal that another process
/// also reads, and the stop does not wait for that for good.
#[derive(Debug, Default)]
pub struct Stopped {
    /// Whether the reader was still running when the stop gave up waiting for it, so that it may
    /// hold keys it took from the console, which the stop cannot count.
    pub still_running: bool,
    /// Whether the stop asked the system to cancel a read of the console the reader was blocked in
    /// and the system took the request. The request can race with the read's own end, so the read
    /// may not have needed it; the console gives the next key to a read that was cancelled.
    pub cancel_asked: bool,
    /// What the reader had taken from the console and not handed on when it ended, the first half
    /// of a key record's character among it. The first half of a character that the reader of
    /// spelled text holds is not among it: it is dropped when the reader ends. Records are counted
    /// as lost typing when the session refused the records; text is kept for the caller but is not
    /// counted, as text left in the channel is not.
    pub left: Vec<TerminalInput>,
}

/// What the reader's thread is woken and cancelled with.
#[cfg(any(not(unix), test))]
pub(crate) struct Wakes {
    /// Ends the reader's wait so that it hears a request of the switch.
    pub(crate) ask: Box<dyn Fn() + Send + Sync>,
    /// Ends the reader's wait so that it sees the stop.
    pub(crate) stop: Box<dyn Fn() + Send + Sync>,
    /// Cancels the read of the console that the reader is blocked in, and says whether there was
    /// one.
    pub(crate) cancel: Box<dyn Fn(&ReaderThread) -> bool + Send + Sync>,
}

/// The thread that reads a console, which ends with what it had taken and not handed on.
#[cfg(any(not(unix), test))]
pub type ReaderThread = std::thread::JoinHandle<Vec<TerminalInput>>;

/// What ends the thread [`spawn_input_reader`] started.
#[cfg(any(not(unix), test))]
pub struct ReaderStop {
    /// Set before the thread is woken, and looked at by the thread before it reads and sends.
    stopped: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Wakes the thread out of its wait, to end.
    wake: Box<dyn Fn() + Send + Sync>,
    /// Cancels the read of the console that the thread is blocked in, which nothing else wakes, and
    /// says whether there was one.
    cancel: Box<dyn Fn(&ReaderThread) -> bool + Send + Sync>,
    /// The reading thread.
    thread: ReaderThread,
}

#[cfg(any(not(unix), test))]
impl ReaderStop {
    /// Wakes the thread, which has ended a moment later: it is waiting for the console and for this
    /// together, and is not part way through a read it cannot leave. A thread that has not ended
    /// after a tenth of a second is in a read of the console that nothing but a cancel ends, and
    /// has that read cancelled, again and again until it has ended or the wait is over. The console
    /// gives the next key to a read that was cancelled, so this is for a thread that would
    /// otherwise go on taking keys.
    ///
    /// A thread that has not ended when the wait is over is left, and the answer says so. It looks
    /// for the stop before it reads the console, asks it anything and sends, so what it does when it
    /// goes on is to end, unless it was already past those looks; what it holds then is not
    /// counted. A request to cancel a read is said as well, since the console gives its next key to
    /// a read that was cancelled.
    pub fn stop(self) -> Stopped {
        self.stop_within(STOP_WAIT)
    }

    /// As [`Self::stop`], waiting up to `wait` for the thread to end.
    fn stop_within(self, wait: std::time::Duration) -> Stopped {
        self.stopped
            .store(true, std::sync::atomic::Ordering::SeqCst);
        (self.wake)();
        let waited = crate::platform::wait_for_a_blocked_reader(
            self.thread,
            crate::platform::Schedule {
                wait,
                cancel_after: CANCEL_AFTER,
                pause: std::time::Duration::from_millis(5),
            },
            &*self.cancel,
        );
        Stopped {
            still_running: waited.still_running,
            cancel_asked: waited.cancel_asked,
            left: waited.result.unwrap_or_default(),
        }
    }
}

/// Starts the thread that reads `console`, and links it to `switch`.
#[cfg(any(not(unix), test))]
pub(crate) fn start_reader<C: ConsoleInput + Send + 'static>(
    mut console: C,
    switch: &InputSwitch,
    wakes: Wakes,
) -> (
    tokio::sync::mpsc::UnboundedReceiver<TerminalInput>,
    ReaderStop,
) {
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    let (answer_to, answers) = std::sync::mpsc::channel();
    let state = std::sync::Arc::new(std::sync::atomic::AtomicU8::new(request::IDLE));
    let spell = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let number = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let switching = Switching {
        ask: std::sync::Arc::clone(&switch.ask),
        give_back: std::sync::Arc::clone(&switch.give_back),
        answers: answer_to,
        state: std::sync::Arc::clone(&state),
        spell: std::sync::Arc::clone(&spell),
        number: std::sync::Arc::clone(&number),
    };
    *switch
        .reader
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(ReaderLine {
        wake: wakes.ask,
        answers,
        state,
        spell,
        number,
        last: 0,
        late: None,
    });
    let stopped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let thread = {
        let stopped = std::sync::Arc::clone(&stopped);
        std::thread::spawn(move || read_console(&mut console, &switching, &sender, &stopped))
    };
    (
        receiver,
        ReaderStop {
            stopped,
            wake: wakes.stop,
            cancel: wakes.cancel,
            thread,
        },
    )
}

/// Where what the reader takes from the console goes, and what becomes of it once the stop is made.
///
/// Every send of the reader goes through here, so that none can skip the look for the stop, and the
/// reader asks here before it reads the console or asks it anything.
#[cfg(any(not(unix), test))]
struct Outlet<'a> {
    sender: &'a tokio::sync::mpsc::UnboundedSender<TerminalInput>,
    /// Set by the stop before it wakes the thread.
    stopped: &'a std::sync::atomic::AtomicBool,
    /// What the reader took from the console and did not hand on.
    left: Vec<TerminalInput>,
}

#[cfg(any(not(unix), test))]
impl Outlet<'_> {
    /// Whether the reader may still read the console or ask it anything: not once the stop is made.
    fn may_touch_the_console(&self) -> bool {
        !self.stopped.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Hands `input` on and says whether the reader should go on. Once the stop is made, or when
    /// nobody receives any more, `input` is kept in `left` instead.
    fn send(&mut self, input: TerminalInput) -> bool {
        if !self.may_touch_the_console() {
            self.left.push(input);
            return false;
        }
        match self.sender.send(input) {
            Ok(()) => true,
            Err(rejected) => {
                self.left.push(rejected.0);
                false
            }
        }
    }
}

/// What handing on the text a console holds came to.
#[cfg(any(not(unix), test))]
enum Handed {
    /// The console has no more.
    Empty,
    /// It had more than [`DRAINS_BEFORE_THE_CHANGE_WAITS`] reads of it.
    Flood,
    /// The stop was made, or nobody receives any more.
    Ended,
}

/// Hands on the text a console spelled: what is not a mouse report as the text it is, and each
/// report as the event it tells of, in the order they came. Bytes that may begin a report are held
/// by `filter` until more come or the wait for them ends. Says whether the reader should go on.
#[cfg(any(not(unix), test))]
fn hand_on_what_was_spelled(
    outlet: &mut Outlet<'_>,
    filter: &mut crate::mouse::SgrMouseFilter,
    bytes: &[u8],
) -> bool {
    for part in filter.push(bytes) {
        let sent = match part {
            crate::mouse::Part::Text(text) => outlet.send(TerminalInput::Bytes(text)),
            crate::mouse::Part::Report(event) => outlet.send(TerminalInput::MouseReport(event)),
        };
        if !sent {
            return false;
        }
    }
    true
}

/// Hands on as text the bytes `filter` held for a report that did not come. Says whether the
/// reader should go on.
#[cfg(any(not(unix), test))]
fn hand_on_what_was_held(
    outlet: &mut Outlet<'_>,
    filter: &mut crate::mouse::SgrMouseFilter,
) -> bool {
    let held = filter.flush();
    held.is_empty() || outlet.send(TerminalInput::Bytes(held))
}

/// Hands on, as text, what the console holds, without waiting for more.
#[cfg(any(not(unix), test))]
fn hand_on_the_text(
    console: &mut impl ConsoleInput,
    outlet: &mut Outlet<'_>,
    filter: &mut crate::mouse::SgrMouseFilter,
) -> Handed {
    for _ in 0..DRAINS_BEFORE_THE_CHANGE_WAITS {
        if !outlet.may_touch_the_console() {
            return Handed::Ended;
        }
        match console.bytes() {
            Ok(bytes) if bytes.is_empty() => {
                // A read that made no text is not the end of what the console holds: it passed
                // over records that make none, or held back the first half of a character, and
                // more may be behind it, to be read before the console is given back.
                match console.holds_input() {
                    Ok(true) => continue,
                    Ok(false) => {}
                    Err(_) => return Handed::Ended,
                }
                // Nothing more is typed ahead, so a first half that no second half followed is
                // the character a lone half is, and what was held for a report is text.
                let half = console.lone_half();
                if (!half.is_empty() && !hand_on_what_was_spelled(outlet, filter, &half))
                    || !hand_on_what_was_held(outlet, filter)
                    || !outlet.may_touch_the_console()
                {
                    return Handed::Ended;
                }
                return Handed::Empty;
            }
            Ok(bytes) => {
                if !hand_on_what_was_spelled(outlet, filter, &bytes) {
                    return Handed::Ended;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return Handed::Ended,
        }
    }
    Handed::Flood
}

/// Makes one switch of the console's input mode with `change`, to the keys spelled or to records
/// (`spell`), and reads the mode back: `spelled` is what the console says of its mode afterwards,
/// whatever `change` said, and the answer is `change`'s unless the mode does not show the switch.
///
/// A reader that could not read the mode back leaves `spelled` as it was, and answers that it
/// could not.
#[cfg(any(not(unix), test))]
fn switched(
    console: &mut impl ConsoleInput,
    spell: bool,
    change: &dyn Fn() -> Result<()>,
    spelled: &mut bool,
) -> Result<()> {
    let answer = change();
    let now = match console.keys_spelled() {
        Ok(now) => now,
        Err(error) => {
            answer?;
            return Err(error);
        }
    };
    *spelled = now;
    answer?;
    if now == spell {
        Ok(())
    } else if spell {
        Err(CliError::Terminal(shown!(
            "the console's input mode does not show that its keys are spelled"
        )))
    } else {
        Err(CliError::Terminal(shown!(
            "the console's input mode does not show that its keys are records again"
        )))
    }
}

/// Reads `console` until its input ends, a batch has nowhere to go, or the stop is made, and
/// returns what it had taken from the console and not handed on.
///
/// The console is read as records until the switch asks. The thread then asks the console to spell
/// its keys, between two reads, and reads its text from then on as it comes, none of it turned into
/// anything. A console that would not spell its keys goes on being read as records. The thread is
/// only ever waiting for the console and for the stop together, and reads the console only when it
/// holds text, so the stop has no read to cancel unless the console keeps a record that the test of
/// `key_can_make_text` has not met.
///
/// `stopped` is set by the stop before it wakes the thread. The thread looks at it as soon as its
/// wait ends, before it reads the console or asks it anything, and again before each send, the
/// request's among them. A thread that was held back between two calls while the stop was made
/// therefore does not go on to read, ask or send when it is let go, unless it was already past the
/// look for the stop; the stop says when it could not wait for a thread to end. What the thread
/// had taken by then is what it returns, with the first half of a character it was holding, so that
/// the caller can count the records among it.
#[cfg(any(not(unix), test))]
fn read_console(
    console: &mut impl ConsoleInput,
    switching: &Switching,
    sender: &tokio::sync::mpsc::UnboundedSender<TerminalInput>,
    stopped: &std::sync::atomic::AtomicBool,
) -> Vec<TerminalInput> {
    use std::sync::atomic::Ordering::SeqCst;

    let mut outlet = Outlet {
        sender,
        stopped,
        left: Vec::new(),
    };
    let mut spelled = false;
    // Whether the console was written what its spelling needs, since it last began to spell. The
    // console's mode says that it spells, and nothing says that of the write, so it is kept apart.
    let mut entered = false;
    let mut filter = crate::mouse::SgrMouseFilter::default();
    let mut in_a_row = 0_u32;
    loop {
        // A console that keeps having input is read a few times, and then a request that has been
        // waiting goes first.
        let requests_first = in_a_row >= READS_BEFORE_A_REQUEST;
        // Bytes that may begin a mouse report wait a short while for the rest of it.
        let woken = console.wait(
            requests_first,
            filter.holds().then_some(crate::mouse::HELD_PREFIX_WAIT),
        );
        in_a_row = if matches!(woken, Ok(Woken::Console)) && !requests_first {
            in_a_row + 1
        } else {
            0
        };
        // Nothing is read from the console or asked of it once the stop has been made, whatever
        // woke the thread.
        if !outlet.may_touch_the_console() {
            break;
        }
        match woken {
            Ok(Woken::Console) if spelled => match console.bytes() {
                Ok(bytes) if bytes.is_empty() => {}
                Ok(bytes) => {
                    if !hand_on_what_was_spelled(&mut outlet, &mut filter, &bytes) {
                        break;
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            },
            Ok(Woken::TimedOut) => {
                if !hand_on_what_was_held(&mut outlet, &mut filter) {
                    break;
                }
            }
            Ok(Woken::Console) => {
                let Ok(reads) = console.records() else {
                    break;
                };
                // Each read goes through the outlet, so that none is lost without being kept.
                let mut open = true;
                for read in reads {
                    open &= outlet.send(match read {
                        ConsoleRead::Keys(keys) => TerminalInput::Keys(keys),
                        ConsoleRead::Mouse(record) => TerminalInput::Mouse(record),
                    });
                }
                if !open {
                    break;
                }
            }
            Ok(Woken::Asked) => {
                // A request the switch withdrew while it waited is not made. The withdrawal is
                // cleared, unless a newer request has already replaced it.
                if switching
                    .state
                    .compare_exchange(request::PENDING, request::TAKEN, SeqCst, SeqCst)
                    .is_err()
                {
                    let _ = switching.state.compare_exchange(
                        request::WITHDRAWN,
                        request::IDLE,
                        SeqCst,
                        SeqCst,
                    );
                    continue;
                }
                // The request that was taken is the one whose number is read now: the switch sets
                // it before it asks, and asks again only once this one is answered or settled.
                let number = switching.number.load(SeqCst);
                let answer = if switching.spell.load(SeqCst) {
                    // The half of a character the reader held, with the records after it, is the
                    // last it will read, and it is handed on to be dropped with the others and
                    // counted.
                    let held = console.held();
                    if !held.is_empty() && !outlet.send(TerminalInput::Keys(held)) {
                        break;
                    }
                    // The console is not asked once the stop has been made: the mode it would be
                    // given is the person's to choose again.
                    if !outlet.may_touch_the_console() {
                        break;
                    }
                    // A console that already spells its keys, and was written what that input
                    // needs, is not asked again. One that spells but was not written it (the
                    // write failed, and so did giving the records back) is asked again, and the
                    // write is made again with it.
                    if spelled && entered {
                        Ok(())
                    } else {
                        let answer = switched(console, true, &*switching.ask, &mut spelled);
                        entered = answer.is_ok();
                        answer
                    }
                } else if !spelled {
                    // A console that was never asked has nothing to give back.
                    Ok(())
                } else {
                    // What was typed ahead is text the console already spelled: it is handed on as
                    // text before the console reports records again, since a record read after the
                    // change would be a character of a sequence the console had spelled.
                    match hand_on_the_text(console, &mut outlet, &mut filter) {
                        Handed::Ended => break,
                        Handed::Flood => Err(CliError::Terminal(shown!(
                            "the console still has text typed ahead, so its keys are not given back yet"
                        ))),
                        Handed::Empty => {
                            let answer =
                                switched(console, false, &*switching.give_back, &mut spelled);
                            if !spelled {
                                // A paste that never closed does not go on into the next time the
                                // console spells its keys, and the console is written again at
                                // that time.
                                filter = crate::mouse::SgrMouseFilter::default();
                                entered = false;
                            }
                            answer
                        }
                    }
                };
                // The request is over before its answer can be heard, so that the next one is not
                // taken for this one.
                switching.state.store(request::IDLE, SeqCst);
                let _ = switching.answers.send((number, answer));
            }
            Ok(Woken::Stop) | Err(_) => break,
        }
    }
    // Whatever half of a character the reader still holds is the last record it took.
    let held = console.held();
    if !held.is_empty() {
        outlet.left.push(TerminalInput::Keys(held));
    }
    outlet.left
}

/// Whether a key record is taken for text in a console that spells its keys itself, which is meant
/// to be whether a read of that text would return for it and not pass over it and wait.
///
/// A key going down that has a character is. One that has none is only when Ctrl is held and the
/// key is not a modifier or a lock: that is how the console stores a NUL (Ctrl+Space and Ctrl+@), on
/// whatever key its keyboard layout names for it, or on none. Shift, Ctrl, Alt, the Windows key and
/// the locks are kept as records the read passes over, and so is any other key with no character
/// and no Ctrl held. The rule also takes for text a key with Ctrl held that the read passes over
/// (the Apps key, a media key, a dead key under AltGr), which only makes one read wait for the next
/// key. A key coming up is not text, except an Alt coming up with the character that was composed
/// on the numeric keypad.
///
/// The rule leans to text, because a record wrongly taken for text makes one read wait for the next
/// key (and a stop that has to cancel that read costs the key the console gives it), and one wrongly
/// taken for none is a key the person typed, taken off the queue and lost. Which key stands for a
/// NUL is the console's layout's to say and not this command's, and the one build and layout it was
/// run on say nothing of the others, so no key is named here.
#[cfg(any(not(unix), test))]
#[must_use]
pub(crate) fn key_can_make_text(key: &kr_term::win32::KeyRecord) -> bool {
    use kr_term::win32::control_keys::{LEFT_CTRL_PRESSED, RIGHT_CTRL_PRESSED};

    /// The Alt key's virtual key.
    const MENU: u16 = 0x12;
    /// The keys that are a modifier or a lock, by their virtual keys: Shift, Ctrl and Alt, the
    /// Windows keys, Caps Lock, Num Lock and Scroll Lock, and the left and right Shift, Ctrl and Alt.
    const MODIFIERS_AND_LOCKS: [u16; 14] = [
        0x10, 0x11, 0x12, 0x5b, 0x5c, 0x14, 0x90, 0x91, 0xa0, 0xa1, 0xa2, 0xa3, 0xa4, 0xa5,
    ];
    if !key.key_down {
        return key.virtual_key == MENU && key.unicode != 0;
    }
    key.unicode != 0
        || (key.control_keys & (LEFT_CTRL_PRESSED | RIGHT_CTRL_PRESSED) != 0
            && !MODIFIERS_AND_LOCKS.contains(&key.virtual_key))
}

/// The UTF-8 of the UTF-16 units a console spelled, with a high surrogate that ended the read kept
/// in `carry` for the read that follows.
///
/// A unit that is no part of a character becomes U+FFFD, as it would anywhere else. A NUL is a NUL.
#[cfg(any(not(unix), test))]
pub(crate) fn utf8_of_console_text(units: &[u16], carry: &mut Option<u16>) -> Vec<u8> {
    let mut all: Vec<u16> = carry.take().into_iter().collect();
    all.extend_from_slice(units);
    if let Some(&last) = all.last()
        && (0xd800..0xdc00).contains(&last)
    {
        *carry = Some(last);
        all.pop();
    }
    char::decode_utf16(all.iter().copied())
        .map(|unit| unit.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect::<String>()
        .into_bytes()
}

/// The text of a first half of a character that no second half followed: the replacement
/// character, as a unit that is no part of a character becomes anywhere else. Nothing when no half
/// is held. The half is taken from `carry`.
#[cfg(any(not(unix), test))]
pub(crate) fn text_of_a_lone_half(carry: &mut Option<u16>) -> Vec<u8> {
    carry.take().map_or_else(Vec::new, |_| {
        char::REPLACEMENT_CHARACTER.to_string().into_bytes()
    })
}

/// One read of the terminal's input.
///
/// A terminal emulator hands this command bytes. A Windows console hands it the keys as the console
/// reported them, and turning those into bytes loses what bytes cannot carry, so the two are not
/// the same kind of input and are not made to look alike on the way in.
#[derive(Clone, PartialEq, Eq)]
pub enum TerminalInput {
    /// What the terminal sent, byte for byte.
    Bytes(Vec<u8>),
    /// A run of key records, in the order the console reported them, for the session to spell as
    /// its terminal asked for. Only a Windows console reports keys this way.
    Keys(Vec<kr_term::win32::KeyRecord>),
    /// A mouse record, which a console window reports only while it has been asked for the mouse.
    /// It is spelled as the report the session's application asked for, and is sent as bytes. Only
    /// a Windows console reports the mouse this way.
    Mouse(crate::mouse::MouseRecord),
    /// A mouse report a console that spells its keys spelled in the text it handed on, taken out
    /// of that text. It is spelled as the report the session's application asked for, and is sent
    /// as bytes. Only a Windows console reports the mouse this way.
    MouseReport(kr_keys::MouseEvent),
}

impl std::fmt::Debug for TerminalInput {
    /// Which kind it is and how much it holds, never what: a read is what a person typed.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Bytes(bytes) => formatter
                .debug_struct("Bytes")
                .field("len", &bytes.len())
                .finish(),
            Self::Keys(keys) => formatter
                .debug_struct("Keys")
                .field("count", &keys.len())
                .finish(),
            Self::Mouse(_) => formatter.debug_struct("Mouse").finish_non_exhaustive(),
            Self::MouseReport(_) => formatter
                .debug_struct("MouseReport")
                .finish_non_exhaustive(),
        }
    }
}

/// Reads the terminal in a blocking thread and hands batches to the caller.
///
/// The thread waits for the terminal and for a pipe at once, and reads only when the terminal has
/// input. [`InputStop::stop`] closes the pipe's other end, which wakes the thread wherever it is
/// waiting, so the thread has ended by the time the stop returns and is never inside a read that
/// the next key typed would end. That holds for every way this command gets its terminal, an open
/// of `/dev/tty` included, unless another process reads the same terminal and takes the input the
/// thread was told was there, which leaves the thread in a read the stop does not wait for. The
/// thread also ends when the terminal's input does, and when a batch has nowhere to go: dropping
/// the receiver alone does not end it, and the thread takes the next key for itself.
///
/// # Errors
///
/// Returns an error when the system will not make the pipe the thread is woken with. No thread is
/// started then: one that could not be woken would take the next key for itself.
#[cfg(unix)]
pub fn spawn_input_reader(
    terminal: std::fs::File,
    _switch: &InputSwitch,
) -> Result<(
    tokio::sync::mpsc::UnboundedReceiver<TerminalInput>,
    InputStop,
)> {
    // Nothing is ever written to the pipe: closing its write end, which `InputStop::stop` does, is
    // what wakes the thread. Both ends close when a program is started, so that a child never
    // holds the write end open and keeps the stop from waking the thread.
    let (woken, wake) = std::io::pipe().map_err(|error| {
        CliError::Terminal(shown!(
            "make the pipe that ends the reading of the terminal's keys: {}",
            Shown::io(&error)
        ))
    })?;
    let (woken, wake) = (
        std::os::fd::OwnedFd::from(woken),
        std::os::fd::OwnedFd::from(wake),
    );
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    // Dropped as the last thing the thread does, which is how the stop sees the thread has ended.
    let (ended_by, ended) = std::sync::mpsc::channel::<()>();
    let thread = std::thread::spawn(move || {
        let _ended = ended_by;
        read_until_woken(terminal, &woken, sender);
    });
    Ok((
        receiver,
        InputStop {
            wake,
            ended,
            thread,
        },
    ))
}

/// Reads `terminal` and hands what it has to `sender` until `woken` is closed, the terminal's input
/// ends, or `sender` has no receiver.
///
/// The pipe is looked at before the terminal, so a stop that finds the terminal ready as well never
/// reads from it.
#[cfg(unix)]
fn read_until_woken(
    mut terminal: std::fs::File,
    woken: &std::os::fd::OwnedFd,
    sender: tokio::sync::mpsc::UnboundedSender<TerminalInput>,
) {
    use std::os::fd::AsFd as _;

    let mut buffer = vec![0_u8; 8 * 1024];
    loop {
        match crate::platform::wait_until_readable(terminal.as_fd(), woken.as_fd()) {
            Ok(ready) if ready.second => return,
            Ok(ready) if !ready.first => continue,
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return,
        }
        match terminal.read(&mut buffer) {
            Ok(0) => return,
            Ok(read) => {
                if sender
                    .send(TerminalInput::Bytes(buffer[..read].to_vec()))
                    .is_err()
                {
                    return;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

/// Reads the console in a blocking thread and hands the keys to the caller as the records the
/// console reported them in.
///
/// Section 8 puts a Windows console on a different footing from a terminal emulator: what it
/// reports is a record with a virtual key, a scan code, one UTF-16 code unit, whether the key went
/// down or came up, the modifier state and a repeat count, and the session spells it as its
/// terminal asked for. A mouse record is handed on as a read of its own kind, and a record that is
/// neither a key nor the mouse's is not read as input.
///
/// Once `switch` has the console spell its keys itself, the thread reads the text the console
/// spells instead, with `ReadConsoleW`, and hands it on as UTF-8.
///
/// The thread ends when the console's input does, when a batch has nowhere to go, or when the
/// returned [`InputStop`] is used. While it reads records it waits for the console, the switch and
/// the stop together, so the stop does not depend on a read being cancelled.
///
/// # Errors
///
/// Returns an error when the system will not make the events the thread is woken with. No thread is
/// started then: one that could not be stopped would take the next key for itself.
#[cfg(not(unix))]
pub fn spawn_input_reader(
    console: std::fs::File,
    switch: &InputSwitch,
) -> Result<(
    tokio::sync::mpsc::UnboundedReceiver<TerminalInput>,
    InputStop,
)> {
    use std::sync::Arc;

    use crate::windows::records::{RecordReader, WakeEvent};

    let stop = Arc::new(WakeEvent::new()?);
    let asked = Arc::new(WakeEvent::new()?);
    let wakes = Wakes {
        ask: {
            let asked = Arc::clone(&asked);
            Box::new(move || asked.signal())
        },
        stop: {
            let stop = Arc::clone(&stop);
            Box::new(move || stop.signal())
        },
        cancel: Box::new(crate::platform::cancel_blocked_read),
    };
    let console = WindowsConsole {
        reader: RecordReader::over(console),
        stop,
        asked,
        carry: None,
    };
    Ok(start_reader(console, switch, wakes))
}

/// The Windows console, as the reader thread reads it.
#[cfg(not(unix))]
struct WindowsConsole {
    reader: crate::windows::records::RecordReader,
    /// Set to end the thread.
    stop: std::sync::Arc<crate::windows::records::WakeEvent>,
    /// Set by the switch to have the thread ask the console to spell its keys.
    asked: std::sync::Arc<crate::windows::records::WakeEvent>,
    /// The high surrogate a read of text ended with, for the read that follows.
    carry: Option<u16>,
}

#[cfg(not(unix))]
impl ConsoleInput for WindowsConsole {
    fn wait(
        &mut self,
        requests_first: bool,
        timeout: Option<std::time::Duration>,
    ) -> Result<Woken> {
        self.reader
            .wait(&self.stop, &self.asked, requests_first, timeout)
    }

    fn records(&mut self) -> Result<Vec<ConsoleRead>> {
        use crate::windows::records::{ConsoleEvent, ReadEvent};

        Ok(self
            .reader
            .read_events()?
            .into_iter()
            .filter_map(|event| match event {
                ReadEvent::Keys(keys) => Some(ConsoleRead::Keys(keys)),
                ReadEvent::Console(ConsoleEvent::Mouse(record)) => Some(ConsoleRead::Mouse(record)),
                // A resize and a focus change are not input to the session.
                ReadEvent::Console(_) => None,
            })
            .collect())
    }

    fn held(&mut self) -> Vec<kr_term::win32::KeyRecord> {
        self.reader.held()
    }

    fn bytes(&mut self) -> std::io::Result<Vec<u8>> {
        if !self.reader.text_waiting()? {
            return Ok(Vec::new());
        }
        let mut units = [0_u16; 4096];
        let read = self.reader.read_text(&mut units)?;
        Ok(utf8_of_console_text(&units[..read], &mut self.carry))
    }

    fn holds_input(&mut self) -> Result<bool> {
        Ok(self.reader.waiting()? > 0)
    }

    fn lone_half(&mut self) -> Vec<u8> {
        text_of_a_lone_half(&mut self.carry)
    }

    fn keys_spelled(&mut self) -> Result<bool> {
        Ok(crate::mouse::keys_are_spelled(self.reader.input_mode()?))
    }
}

/// What ends the thread [`spawn_input_reader`] started.
///
/// A command that goes on after an attachment has ended (a window held open on a failure) reads
/// the terminal itself, and must be the only one reading it: a reader left waiting for a key would
/// take the first one, and the command needs it.
#[cfg(unix)]
pub struct InputStop {
    /// The write end of the pipe the thread also waits on; closing it wakes the thread.
    wake: std::os::fd::OwnedFd,
    /// Never sent on; its sender is the thread's, and is gone when the thread has ended.
    ended: std::sync::mpsc::Receiver<()>,
    /// The reading thread.
    thread: std::thread::JoinHandle<()>,
}

#[cfg(unix)]
impl InputStop {
    /// Ends the thread, which has ended when this returns, except as the end of this says.
    ///
    /// The thread is waiting for the terminal and the pipe together, or has read what the terminal
    /// had and is about to look again, so closing the pipe ends it a moment later, and a key typed
    /// after this returns is the next reader's. The wait is bounded all the same: a thread that is
    /// inside a read because another process took the input it was told was there is left to end
    /// with the next key or with the process, and the stop does not hold the end of the attachment
    /// for it.
    pub fn stop(self) -> Stopped {
        self.stop_within(STOP_WAIT)
    }

    /// As [`Self::stop`], waiting up to `wait` for the thread to end.
    fn stop_within(self, wait: std::time::Duration) -> Stopped {
        drop(self.wake);
        if !matches!(
            self.ended.recv_timeout(wait),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ) {
            let _ = self.thread.join();
        }
        Stopped::default()
    }
}

/// What ends the thread [`spawn_input_reader`] started.
#[cfg(not(unix))]
pub type InputStop = ReaderStop;

/// What an attachment needs to know of the session it attaches to.
///
/// A session on this host is named by the descriptor its worker published. A session in another
/// environment has no descriptor here, because the worker's endpoint and key are that
/// environment's own, so what the attachment uses is what both have: the session, the environment
/// it is in, and the number a person knows it by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Attaching {
    /// The session.
    pub session_id: SessionId,
    /// The environment it runs in.
    pub environment_id: kr_protocol::ids::EnvironmentId,
    /// The number a person selects it by inside that environment.
    pub display_number: DisplayNumber,
}

impl From<&WorkerDescriptor> for Attaching {
    fn from(descriptor: &WorkerDescriptor) -> Self {
        Self {
            session_id: descriptor.session_id,
            environment_id: descriptor.environment_id,
            display_number: descriptor.display_number,
        }
    }
}

impl Attaching {
    /// The action target that names this session.
    #[must_use]
    pub fn target(&self) -> ActionTarget {
        ActionTarget {
            environment_id: self.environment_id,
            session_id: Nullable::some(self.session_id),
            session_epoch: Nullable::some(SessionEpoch::V1),
            application_instance_id: Nullable::null(),
            agent_binding_revision: Nullable::null(),
        }
    }
}

/// Returns the action target that names this worker's session.
#[must_use]
pub fn target(descriptor: &WorkerDescriptor) -> ActionTarget {
    Attaching::from(descriptor).target()
}

async fn call<P: serde::Serialize + ?Sized, T: kr_protocol::wire::WireMessage>(
    client: &mut impl Link,
    method: Method,
    target: ActionTarget,
    params: &P,
) -> Result<T> {
    let action_id = ActionId::new(kr_ipc::new_uuid());
    let outcome = client.mutate(method, action_id, target, params).await?;
    let value = outcome.map_err(CliError::Refused)?;
    value.to_typed().map_err(|error| {
        CliError::Other(shown!(
            "the host's answer could not be read: {}",
            Shown::cbor(&error)
        ))
    })
}

#[cfg(all(test, unix))]
mod tests {
    use super::RestorationGuard;
    use crate::terminal::SavedModes;

    /// A guard that leaves without answering is reported at once, with how it left.
    ///
    /// This is about the report pipe rather than the deadline. A `Command` holds this process's own
    /// copy of the write end for as long as it is alive, and while that copy is open a guard that
    /// has already gone leaves a pipe that never reaches its end: the read waits out the whole
    /// bound and then calls that guard "still running". [`RestorationGuard::start`] owns the
    /// `Command` and returns before anything waits, which is what closes it. This goes through the
    /// whole of [`RestorationGuard::arm_on_handle`], which is everything `arm` does but opening the
    /// terminal, so a change that put the waiting back beside the `Command` fails here: the report
    /// then says the guard was still running, where this one says it ended.
    #[test]
    fn a_guard_that_leaves_without_answering_is_reported_without_waiting_out_the_bound() {
        let terminal = std::fs::File::create(
            std::env::temp_dir().join(format!("kalareach-guard-test-{}", std::process::id())),
        )
        .expect("somewhere for the guard's own output to go");
        let saved = SavedModes {
            input: 0,
            output: 0,
            control: 0,
            local: 0,
            special: Vec::new(),
        };

        // `false` takes the arguments it is given, ignores them and exits, which is a guard that
        // never reports readiness.
        let refusal = RestorationGuard::arm_on_handle(
            std::path::Path::new("/usr/bin/false"),
            terminal,
            &saved,
        )
        .expect_err("it exits without answering, so there is nothing to confirm")
        .to_string();

        assert!(
            refusal.contains("ended without answering"),
            "and the attach is told which of the four it was: {refusal}"
        );
        assert!(
            refusal.contains("exit status: 1"),
            "with how the guard left, which `false` leaves as status 1: {refusal}"
        );
    }
}

#[cfg(test)]
mod a_worker_of_another_build {
    use super::check_build;
    use crate::CliError;
    use kr_protocol::error::ErrorCode;
    use kr_protocol::hello::{PACKAGE_VERSION, PackageVersion};
    use kr_protocol::ids::BuildId;
    use kr_protocol::local::LocalBuild;
    use kr_protocol::session::DisplayNumber;

    /// The action the refusal's code calls for.
    const UPDATE: &str = "Update this app or the host: their versions do not agree.";

    fn stated(build_id: &str, protocol_version: PackageVersion) -> LocalBuild {
        LocalBuild {
            build_id: BuildId::new(build_id).expect("a build identifier"),
            protocol_version,
        }
    }

    /// A version of another compatibility level than this build's.
    fn another_level() -> PackageVersion {
        if PACKAGE_VERSION.major == 0 {
            PackageVersion::new(0, PACKAGE_VERSION.minor + 1, 0)
        } else {
            PackageVersion::new(PACKAGE_VERSION.major + 1, 0, 0)
        }
    }

    /// What a refusal says to a person, with its code and its exit status, which are the refused
    /// request's: the sentence, then the direct action its code calls for.
    fn refused(stated: Option<&LocalBuild>) -> String {
        let refusal = check_build(stated, DisplayNumber::new(3)).expect_err("refused");
        assert!(
            matches!(&refusal, CliError::Refused(error) if error.code == ErrorCode::UnsupportedSchema),
            "{refusal}"
        );
        assert_eq!(refusal.code(), ErrorCode::UnsupportedSchema);
        assert_eq!(refusal.exit_code(), 8);
        assert_eq!(
            kr_client::retry::user_action(ErrorCode::UnsupportedSchema).message(),
            UPDATE
        );
        refusal.to_string()
    }

    /// A worker of this build's protocol version is attached to, and so is one whose version is a
    /// patch number apart: a change that takes only the next patch number changes no type.
    #[test]
    fn a_worker_of_this_protocol_version_or_a_patch_number_apart_is_attached_to() {
        let this = LocalBuild::this(BuildId::new("kr-worker/0.1.0").expect("a build identifier"));
        assert!(check_build(Some(&this), DisplayNumber::new(3)).is_ok());
        let patched = stated(
            "kr-worker/0.1.0",
            PackageVersion::new(
                PACKAGE_VERSION.major,
                PACKAGE_VERSION.minor,
                PACKAGE_VERSION.patch + 1,
            ),
        );
        assert!(check_build(Some(&patched), DisplayNumber::new(3)).is_ok());
    }

    /// A worker of another compatibility level is refused, and the refusal names both builds,
    /// both versions and what to do.
    #[test]
    fn a_worker_of_another_protocol_version_is_refused_naming_both_builds() {
        let theirs = another_level();
        assert_eq!(
            refused(Some(&stated("kr-worker/0.1.0", theirs))),
            format!(
                "session 3 runs on kr-worker/0.1.0 with protocol {theirs}, and this is {} with \
                 protocol {PACKAGE_VERSION}: this kr cannot show a session whose worker speaks \
                 another protocol version. Close the session with `kr close 3`, or attach with a \
                 kr of the worker's build\n{UPDATE}",
                crate::build_id().as_str()
            )
        );
    }

    /// A worker that states no build is of a build before the statement, and is refused as one.
    #[test]
    fn a_worker_that_states_no_build_is_refused_as_an_earlier_build() {
        assert_eq!(
            refused(None),
            format!(
                "session 3 runs on a worker of an earlier build, which does not state its build \
                 or its protocol version, and this is {} with protocol {PACKAGE_VERSION}: this kr \
                 cannot show a session whose worker speaks another protocol version. Close the \
                 session with `kr close 3`, or attach with a kr of the worker's build\n{UPDATE}",
                crate::build_id().as_str()
            )
        );
    }

    /// The refusal is a `Shown`: a build identifier is said when it is a program's name and a
    /// release, and any other text a worker states is replaced rather than repeated. The negative
    /// control is the identifier of the test above, which is said.
    #[test]
    fn a_build_identifier_that_is_not_a_name_and_a_release_is_not_repeated() {
        let long = format!("kr-worker/{}1", "1.".repeat(40));
        for text in [
            "kr-worker/0.1.0\u{202e}",
            "kr-worker/0.1.0 with protocol 9.9.9",
            "../kr-worker/0.1.0",
            "Kr-Worker/0.1.0",
            "kr-worker/0.1.0-rc.1",
            "kr-worker/",
            "kr-worker/0..1",
            "1kr/0.1.0",
            "kr-worker",
            long.as_str(),
        ] {
            let said = refused(Some(&stated(text, another_level())));
            assert!(!said.contains(text), "{text:?} is not repeated: {said}");
            assert!(
                said.contains("runs on [a build this kr does not name] with protocol"),
                "{said}"
            );
        }
        let said = refused(Some(&stated("kr-worker/0.1.0", another_level())));
        assert!(
            said.contains("runs on kr-worker/0.1.0 with protocol"),
            "{said}"
        );
    }
}

/// The thread that reads a console, run over a console the case holds both ends of.
#[cfg(test)]
mod reader {
    use std::collections::VecDeque;
    use std::sync::mpsc;
    use std::sync::{Arc, Mutex};

    use kr_client::shown::Shown;
    use kr_term::win32::KeyRecord;
    use tokio::sync::mpsc::UnboundedReceiver;

    use super::{
        ConsoleInput, ConsoleRead, DRAINS_BEFORE_THE_CHANGE_WAITS, InputSwitch,
        READS_BEFORE_A_REQUEST, ReaderStop, Stopped, TerminalInput, Wakes, Woken,
        key_can_make_text, start_reader, text_of_a_lone_half, utf8_of_console_text,
    };
    use crate::error::{CliError, Result};

    /// What the thread asked of the console, in order.
    type Steps = Arc<Mutex<Vec<&'static str>>>;

    /// The bound each wait of the thread was given, in order.
    type Bounds = Arc<Mutex<Vec<Option<std::time::Duration>>>>;

    /// How long a stop waits for a thread that a case expects to end, a bound that no case reaches
    /// when the code is right, so that a case that fails ends with a message and not with a hang.
    /// Whether the thread ends is decided by the thread, and never by how much of this has passed.
    const LIVENESS: std::time::Duration = std::time::Duration::from_secs(60);

    /// What a console says of its input mode, and whether it takes a change of it.
    #[derive(Default)]
    struct Mode {
        /// Whether the console spells its keys.
        spelled: std::sync::atomic::AtomicBool,
        /// Whether the console answers a change and keeps its mode as it was.
        keeps_its_mode: std::sync::atomic::AtomicBool,
        /// Whether the console does not answer when its mode is read.
        unreadable: std::sync::atomic::AtomicBool,
        /// Whether the write that follows the console's spelling fails.
        refuses_the_write: std::sync::atomic::AtomicBool,
        /// Whether the change that gives the console's records back fails and leaves its mode as
        /// it was.
        fails_to_give_back: std::sync::atomic::AtomicBool,
        /// The text of a first half of a character the console holds back, once.
        lone_half: Mutex<Option<Vec<u8>>>,
    }

    impl Mode {
        /// The console takes a change of its mode, unless the case says it keeps its mode.
        fn takes(&self, spelled: bool) {
            use std::sync::atomic::Ordering::SeqCst;

            if !self.keeps_its_mode.load(SeqCst) {
                self.spelled.store(spelled, SeqCst);
            }
        }
    }

    /// A console that answers a wait with what the case sent it, hands over the key records the
    /// case scripted, and hands over the bytes the case sends. A request goes ahead of the input
    /// the console holds only when the reader says it should.
    struct Scripted {
        wakes: mpsc::Receiver<Woken>,
        pending: VecDeque<Woken>,
        /// Holds the reader back from its first wait until the case has queued what it wants.
        start: Option<mpsc::Receiver<()>>,
        reads: VecDeque<Vec<ConsoleRead>>,
        held: Vec<KeyRecord>,
        bytes: mpsc::Receiver<Vec<u8>>,
        /// What the case sent that no read has taken yet, one read each.
        queued: VecDeque<Vec<u8>>,
        steps: Steps,
        bounds: Bounds,
        mode: Arc<Mode>,
        /// Holds the thread inside one of its calls, once, until the case lets it go.
        pause: Option<Pause>,
    }

    /// Where the thread is held, and the two ends of the holding.
    struct Pause {
        /// The call it is held at: `"wait"`, `"records"`, `"bytes"` or `"held"`, after the call has
        /// done what it does and before it returns.
        at: &'static str,
        /// Told when the thread is there.
        arrived: mpsc::Sender<()>,
        /// Waited on until the case lets the thread go.
        release: mpsc::Receiver<()>,
    }

    impl Scripted {
        /// Holds the thread here if the case asked for it at this call.
        fn paused_at(&mut self, call: &'static str) {
            if self.pause.as_ref().is_some_and(|pause| pause.at == call)
                && let Some(pause) = self.pause.take()
            {
                let _ = pause.arrived.send(());
                let _ = pause.release.recv();
            }
        }
    }

    impl ConsoleInput for Scripted {
        fn wait(
            &mut self,
            requests_first: bool,
            timeout: Option<std::time::Duration>,
        ) -> Result<Woken> {
            self.bounds.lock().expect("bounds").push(timeout);
            if let Some(start) = self.start.take() {
                let _ = start.recv();
            }
            while let Ok(woken) = self.wakes.try_recv() {
                self.pending.push_back(woken);
            }
            if self.pending.is_empty() {
                match self.wakes.recv() {
                    Ok(woken) => self.pending.push_back(woken),
                    Err(_) => return Ok(Woken::Stop),
                }
            }
            let request = requests_first
                .then(|| self.pending.iter().position(|woken| *woken == Woken::Asked))
                .flatten();
            if requests_first {
                self.steps.lock().expect("steps").push("requests first");
            }
            let woken = match request {
                Some(at) => self.pending.remove(at).expect("it is there"),
                None => self.pending.pop_front().expect("something is pending"),
            };
            self.paused_at("wait");
            Ok(woken)
        }

        fn records(&mut self) -> Result<Vec<ConsoleRead>> {
            self.steps.lock().expect("steps").push("records");
            let read = self.reads.pop_front().unwrap_or_default();
            self.paused_at("records");
            Ok(read)
        }

        fn held(&mut self) -> Vec<KeyRecord> {
            let held = std::mem::take(&mut self.held);
            self.paused_at("held");
            held
        }

        fn bytes(&mut self) -> std::io::Result<Vec<u8>> {
            self.steps.lock().expect("steps").push("bytes");
            self.queued.extend(self.bytes.try_iter());
            let read = self.queued.pop_front().unwrap_or_default();
            self.paused_at("bytes");
            Ok(read)
        }

        fn holds_input(&mut self) -> Result<bool> {
            self.queued.extend(self.bytes.try_iter());
            Ok(!self.queued.is_empty())
        }

        fn lone_half(&mut self) -> Vec<u8> {
            self.steps.lock().expect("steps").push("lone half");
            self.mode
                .lone_half
                .lock()
                .expect("the half")
                .take()
                .unwrap_or_default()
        }

        fn keys_spelled(&mut self) -> Result<bool> {
            use std::sync::atomic::Ordering::SeqCst;

            if self.mode.unreadable.load(SeqCst) {
                return Err(CliError::Terminal(Shown::said(
                    "the console did not answer",
                )));
            }
            Ok(self.mode.spelled.load(SeqCst))
        }
    }

    /// The reads of a console that reports key runs only.
    fn as_reads(keys: Vec<Vec<Vec<KeyRecord>>>) -> Vec<Vec<ConsoleRead>> {
        keys.into_iter()
            .map(|runs| runs.into_iter().map(ConsoleRead::Keys).collect())
            .collect()
    }

    /// The thread, and the ends of its console the case holds.
    struct Run {
        input: UnboundedReceiver<TerminalInput>,
        switch: InputSwitch,
        wakes: mpsc::Sender<Woken>,
        bytes: mpsc::Sender<Vec<u8>>,
        /// Lets a reader that was held back start.
        go: mpsc::Sender<()>,
        /// Says that the switch has woken the reader.
        woke: mpsc::Receiver<()>,
        /// Says that the stop has woken the reader.
        stopping: mpsc::Receiver<()>,
        /// Says that the stop asked to cancel a read of the console.
        cancelled: mpsc::Receiver<()>,
        /// Whether a cancel finds a read of the console to cancel.
        finds_a_read: Arc<std::sync::atomic::AtomicBool>,
        /// Says that the thread is held at the call the case asked for.
        held: mpsc::Receiver<()>,
        /// Lets the thread go from where it is held.
        release: mpsc::Sender<()>,
        steps: Steps,
        bounds: Bounds,
        /// What the console says of its input mode.
        mode: Arc<Mode>,
        stop: Option<ReaderStop>,
    }

    impl Run {
        /// Starts the thread over a console whose reads of key records are `keys`, in order, which
        /// holds `held` for the switch, and which spells its keys itself when asked if `will_spell`.
        fn started(
            will_spell: bool,
            keys: Vec<Vec<Vec<KeyRecord>>>,
            held: Vec<KeyRecord>,
            wake_reaches_the_reader: bool,
            held_back: bool,
        ) -> Self {
            Self::built(
                will_spell,
                as_reads(keys),
                held,
                wake_reaches_the_reader,
                held_back,
                None,
            )
        }

        /// Starts the thread over a console whose reads are `reads`, in order, key runs and mouse
        /// records as the console reported them.
        fn reading(reads: Vec<Vec<ConsoleRead>>) -> Self {
            Self::built(true, reads, Vec::new(), true, false, None)
        }

        /// Starts the thread over a console that holds it inside its call `at`, once.
        fn paused(at: &'static str, keys: Vec<Vec<Vec<KeyRecord>>>, held: Vec<KeyRecord>) -> Self {
            Self::built(true, as_reads(keys), held, true, false, Some(at))
        }

        fn built(
            will_spell: bool,
            reads: Vec<Vec<ConsoleRead>>,
            held: Vec<KeyRecord>,
            wake_reaches_the_reader: bool,
            held_back: bool,
            pause_at: Option<&'static str>,
        ) -> Self {
            let (wakes, heard) = mpsc::channel();
            let (bytes, spelled) = mpsc::channel();
            let (go, start) = mpsc::channel();
            let (woke_to, woke) = mpsc::channel();
            let (stopping_to, stopping) = mpsc::channel();
            let (cancelled_to, cancelled) = mpsc::channel();
            let finds_a_read = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let (arrived, held_at) = mpsc::channel();
            let (release, released) = mpsc::channel();
            let steps: Steps = Arc::default();
            let bounds: Bounds = Arc::default();
            let asked = Arc::clone(&steps);
            let given_back = Arc::clone(&steps);
            let written = Arc::clone(&steps);
            let mode: Arc<Mode> = Arc::default();
            let spells = Arc::clone(&mode);
            let reports = Arc::clone(&mode);
            let writes = Arc::clone(&mode);
            let switch = InputSwitch::new(
                move || {
                    asked.lock().expect("steps").push("ask");
                    if will_spell {
                        spells.takes(true);
                        Ok(())
                    } else {
                        Err(CliError::Terminal(Shown::said("the console refused")))
                    }
                },
                move || {
                    given_back.lock().expect("steps").push("give back");
                    if reports
                        .fails_to_give_back
                        .load(std::sync::atomic::Ordering::SeqCst)
                    {
                        return Err(CliError::Terminal(Shown::said("the console refused")));
                    }
                    reports.takes(false);
                    Ok(())
                },
                move || {
                    written.lock().expect("steps").push("write");
                    if writes
                        .refuses_the_write
                        .load(std::sync::atomic::Ordering::SeqCst)
                    {
                        Err(CliError::Terminal(Shown::said(
                            "the console refused the write",
                        )))
                    } else {
                        Ok(())
                    }
                },
            );
            let console = Scripted {
                wakes: heard,
                pending: VecDeque::new(),
                start: held_back.then_some(start),
                reads: reads.into(),
                held,
                bytes: spelled,
                queued: VecDeque::new(),
                steps: Arc::clone(&steps),
                bounds: Arc::clone(&bounds),
                mode: Arc::clone(&mode),
                pause: pause_at.map(|at| Pause {
                    at,
                    arrived,
                    release: released,
                }),
            };
            let reader_wakes = Wakes {
                ask: {
                    let wakes = wakes.clone();
                    Box::new(move || {
                        if wake_reaches_the_reader {
                            let _ = wakes.send(Woken::Asked);
                        }
                        let _ = woke_to.send(());
                    })
                },
                stop: {
                    let wakes = wakes.clone();
                    Box::new(move || {
                        let _ = wakes.send(Woken::Stop);
                        let _ = stopping_to.send(());
                    })
                },
                // The console of a case has no read that nothing else wakes, unless the case says it
                // has; the case hears of every cancel.
                cancel: Box::new({
                    let finds_a_read = Arc::clone(&finds_a_read);
                    move |_| {
                        let _ = cancelled_to.send(());
                        finds_a_read.load(std::sync::atomic::Ordering::SeqCst)
                    }
                }),
            };
            let (input, stop) = start_reader(console, &switch, reader_wakes);
            Self {
                input,
                switch,
                wakes,
                bytes,
                go,
                woke,
                stopping,
                cancelled,
                finds_a_read,
                held: held_at,
                release,
                steps,
                bounds,
                mode,
                stop: Some(stop),
            }
        }

        fn start(will_spell: bool, keys: Vec<Vec<Vec<KeyRecord>>>) -> Self {
            Self::started(will_spell, keys, Vec::new(), true, false)
        }

        /// The console has input to read.
        fn has_input(&self) {
            self.wakes.send(Woken::Console).expect("the reader waits");
        }

        /// The next thing the thread handed on, within ten seconds.
        fn next(&mut self) -> TerminalInput {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            loop {
                match self.input.try_recv() {
                    Ok(read) => return read,
                    Err(_) => {
                        assert!(
                            std::time::Instant::now() < deadline,
                            "the reader handed nothing on in ten seconds"
                        );
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                }
            }
        }

        /// Makes the stop of a thread the case expects to end, which returns once it has: the wait
        /// is a liveness bound. A case about a thread that does not end makes the stop with the
        /// product's wait, `ReaderStop::stop`.
        fn stops(&mut self) -> Stopped {
            self.stop
                .take()
                .expect("the stop is made once")
                .stop_within(LIVENESS)
        }

        /// Ends the thread, and returns what it asked of the console.
        fn ends(mut self) -> Vec<&'static str> {
            let stopped = self.stops();
            assert!(!stopped.still_running, "the reader ended");
            self.steps.lock().expect("steps").clone()
        }

        /// Everything the thread has handed on so far, without waiting for more.
        fn handed_so_far(&mut self) -> Vec<TerminalInput> {
            let mut handed = Vec::new();
            while let Ok(read) = self.input.try_recv() {
                handed.push(read);
            }
            handed
        }

        /// Waits for the thread to end, within ten seconds, without making the stop.
        fn waits_for_the_reader_to_end(&self) {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            let thread = &self.stop.as_ref().expect("the stop is not made yet").thread;
            while !thread.is_finished() {
                assert!(
                    std::time::Instant::now() < deadline,
                    "the reader did not end in ten seconds"
                );
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }

        /// What the thread handed on until it ended, and what it asked of the console. Waits for
        /// the thread to end, which closes its channel, within ten seconds.
        fn handed_on_until_it_ends(&mut self) -> (Vec<TerminalInput>, Vec<&'static str>) {
            use tokio::sync::mpsc::error::TryRecvError;

            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            let mut handed = Vec::new();
            loop {
                match self.input.try_recv() {
                    Ok(read) => handed.push(read),
                    Err(TryRecvError::Disconnected) => break,
                    Err(TryRecvError::Empty) => {
                        assert!(
                            std::time::Instant::now() < deadline,
                            "the reader did not end in ten seconds"
                        );
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                }
            }
            (handed, self.steps.lock().expect("steps").clone())
        }
    }

    /// A mouse record the console reports is handed on as one read of its own kind, in the place it
    /// came between the keys that went before and after it, and is never taken for a key.
    #[test]
    fn a_mouse_record_is_handed_on_in_the_place_the_console_reported_it() {
        let (down, up) = (key(65, 97, true), key(65, 97, false));
        let record = crate::mouse::MouseRecord {
            column: 3,
            row: 4,
            buttons: 1,
            control_keys: 0,
            flags: 0,
        };
        let mut run = Run::reading(vec![vec![
            ConsoleRead::Keys(vec![down]),
            ConsoleRead::Mouse(record),
            ConsoleRead::Keys(vec![up]),
        ]]);
        run.has_input();
        assert_eq!(run.next(), TerminalInput::Keys(vec![down]));
        assert_eq!(run.next(), TerminalInput::Mouse(record));
        assert_eq!(run.next(), TerminalInput::Keys(vec![up]));
        let steps = run.ends();
        assert_eq!(steps, ["records"], "one read of the console held all three");
    }

    fn key(code: u16, unicode: u16, key_down: bool) -> KeyRecord {
        KeyRecord {
            virtual_key: code,
            scan_code: 0,
            unicode,
            key_down,
            control_keys: 0,
            repeat: 1,
        }
    }

    /// The reader asks the console to spell its keys between two of its reads. It has handed on as
    /// records every record it read before, reads no record after, and reads the console's text
    /// only once the console has been asked.
    #[test]
    fn the_console_is_asked_between_two_reads_and_its_bytes_are_read_after() {
        let down = key(u16::from(b'A'), u16::from(b'a'), true);
        let up = key(u16::from(b'A'), u16::from(b'a'), false);
        // What a reader of records would get once the console spells its keys: a character of a
        // sequence and nothing of a NUL. A reader that kept reading records would hand this on.
        let records_after = key(0, u16::from(b'z'), true);
        let mut run = Run::start(
            true,
            vec![vec![vec![down]], vec![vec![up]], vec![vec![records_after]]],
        );
        run.has_input();
        run.has_input();
        run.switch.engage().expect("the console spells its keys");
        assert_eq!(run.next(), TerminalInput::Keys(vec![down]));
        assert_eq!(run.next(), TerminalInput::Keys(vec![up]));

        run.bytes.send(b"x".to_vec()).expect("the reader waits");
        run.has_input();
        assert_eq!(run.next(), TerminalInput::Bytes(b"x".to_vec()));
        run.switch
            .engage()
            .expect("a console that spells its keys already is not asked again");

        let steps = run.ends();
        let asked = steps.iter().position(|step| *step == "ask").expect("asked");
        assert_eq!(
            steps[..asked],
            ["records", "records"],
            "the records the console held are read before it is asked"
        );
        assert_eq!(
            steps[asked + 1],
            "write",
            "the console is written right after it is asked: {steps:?}"
        );
        assert!(
            steps[asked + 2..].iter().all(|step| *step == "bytes"),
            "nothing but bytes is read after it, and it is asked once: {steps:?}"
        );
    }

    /// What the console spells reaches the session as it spelled it: a NUL (Ctrl+Space), a key held
    /// down (the same byte again) and a sequence. A console that has no byte to give hands on
    /// nothing.
    #[test]
    fn the_bytes_a_console_spells_are_handed_on_as_they_are() {
        let mut run = Run::start(true, Vec::new());
        run.switch.engage().expect("the console spells its keys");
        run.has_input();
        let spelled = [0x00, b'a', b'a', b'a', 0x1b, b'[', b'A', 0xc3, 0xa9];
        run.bytes.send(spelled.to_vec()).expect("the reader waits");
        run.has_input();
        assert_eq!(run.next(), TerminalInput::Bytes(spelled.to_vec()));
        run.bytes.send(b"b".to_vec()).expect("the reader waits");
        run.has_input();
        assert_eq!(
            run.next(),
            TerminalInput::Bytes(b"b".to_vec()),
            "nothing was handed on for the input that held no byte"
        );
        run.ends();
    }

    /// The event a mouse report of a button's press, or a wheel notch, at a cell tells of.
    fn told(action: kr_keys::MouseAction, column: u32, row: u32) -> TerminalInput {
        TerminalInput::MouseReport(kr_keys::MouseEvent {
            action,
            column,
            row,
            modifiers: kr_keys::Modifiers::default(),
        })
    }

    /// A mouse report in the text a console spelled is handed on as the event it tells of, in its
    /// place between the text before it and the text after, and is not text.
    #[test]
    fn a_mouse_report_in_the_text_a_console_spells_is_handed_on_as_an_event_in_its_place() {
        use kr_keys::{MouseAction, MouseButton, WheelDirection};

        let mut run = Run::start(true, Vec::new());
        run.switch.engage().expect("the console spells its keys");
        run.bytes
            .send(b"ab\x1b[<0;10;5Mcd\x1b[<65;3;4M".to_vec())
            .expect("the reader waits");
        run.has_input();
        assert_eq!(run.next(), TerminalInput::Bytes(b"ab".to_vec()));
        assert_eq!(
            run.next(),
            told(MouseAction::Press(MouseButton::Left), 9, 4)
        );
        assert_eq!(run.next(), TerminalInput::Bytes(b"cd".to_vec()));
        assert_eq!(
            run.next(),
            told(MouseAction::Wheel(WheelDirection::Down), 2, 3)
        );
        run.ends();
    }

    /// A report whose bytes come in two reads is handed on as the one event, and the text on either
    /// side of it as text, with no wait for more between the reads.
    #[test]
    fn a_report_cut_across_two_reads_of_the_console_is_handed_on_as_one_event() {
        use kr_keys::{MouseAction, MouseButton};

        let mut run = Run::start(true, Vec::new());
        run.switch.engage().expect("the console spells its keys");
        run.bytes
            .send(b"ab\x1b[<0;1".to_vec())
            .expect("the reader waits");
        run.has_input();
        assert_eq!(run.next(), TerminalInput::Bytes(b"ab".to_vec()));
        run.bytes
            .send(b"0;5Mcd".to_vec())
            .expect("the reader waits");
        run.has_input();
        assert_eq!(
            run.next(),
            told(MouseAction::Press(MouseButton::Left), 9, 4)
        );
        assert_eq!(run.next(), TerminalInput::Bytes(b"cd".to_vec()));
        run.ends();
    }

    /// Bytes that may begin a report are held, and the wait that follows has the short bound that
    /// names how long they are held; no other wait is bounded. When that wait runs out with nothing
    /// more read, what was held is handed on as the text it is: a lone Escape is the key.
    #[test]
    fn bytes_that_may_begin_a_report_are_handed_on_as_text_when_the_wait_for_the_rest_runs_out() {
        let mut run = Run::start(true, Vec::new());
        let bounds = Arc::clone(&run.bounds);
        run.switch.engage().expect("the console spells its keys");
        run.bytes.send(b"a\x1b".to_vec()).expect("the reader waits");
        run.has_input();
        assert_eq!(run.next(), TerminalInput::Bytes(b"a".to_vec()));
        run.wakes.send(Woken::TimedOut).expect("the reader waits");
        assert_eq!(
            run.next(),
            TerminalInput::Bytes(b"\x1b".to_vec()),
            "the lone Escape is handed on once the wait ends"
        );
        run.ends();
        let bounds = bounds.lock().expect("bounds").clone();
        let bounded: Vec<_> = bounds.iter().filter_map(|bound| *bound).collect();
        assert_eq!(
            bounded,
            [crate::mouse::HELD_PREFIX_WAIT],
            "only the wait after the held byte is bounded: {bounds:?}"
        );
    }

    /// What was held for a report when the console is given back as records is handed on as text,
    /// and a paste that never closed is forgotten: the mouse reports that come once the console
    /// spells its keys again are reports and not the text of a paste.
    #[test]
    fn what_is_held_and_an_open_paste_do_not_outlast_the_console_being_given_back() {
        use kr_keys::{MouseAction, MouseButton};

        let mut run = Run::start(true, Vec::new());
        run.switch.follow_paste(true).expect("the console spells");
        run.bytes
            .send(b"\x1b[<0;1".to_vec())
            .expect("the reader waits");
        run.has_input();
        run.switch
            .follow_paste(false)
            .expect("the console reports records again");
        assert_eq!(
            run.next(),
            TerminalInput::Bytes(b"\x1b[<0;1".to_vec()),
            "what was held is text once there is nothing more to wait for"
        );
        run.switch.follow_paste(true).expect("the console spells");
        run.bytes
            .send(b"\x1b[200~ab".to_vec())
            .expect("the reader waits");
        run.has_input();
        assert_eq!(run.next(), TerminalInput::Bytes(b"\x1b[200~ab".to_vec()));
        run.switch
            .follow_paste(false)
            .expect("the console reports records again");
        run.switch.follow_paste(true).expect("the console spells");
        run.bytes
            .send(b"\x1b[<0;10;5M".to_vec())
            .expect("the reader waits");
        run.has_input();
        assert_eq!(
            run.next(),
            told(MouseAction::Press(MouseButton::Left), 9, 4),
            "the paste that never closed is not still open"
        );
        run.ends();
    }

    /// How often a thread of `steps` is at `step`.
    fn times(steps: &[&'static str], step: &str) -> usize {
        steps.iter().filter(|done| **done == step).count()
    }

    /// While the application has bracketed paste on, the console spells its keys and the reader
    /// hands its text on; when the application turns it off, the console reports records again and
    /// the reader reads records. What was typed ahead and not yet read when it turned off is handed
    /// on as the text it is, before the console is given the records back: a record read after the
    /// change would be a character of a sequence the console had spelled.
    #[test]
    fn the_console_spells_its_keys_while_bracketed_paste_is_on_and_reports_records_after() {
        let down = key(u16::from(b'A'), u16::from(b'a'), true);
        let up = key(u16::from(b'A'), u16::from(b'a'), false);
        let mut run = Run::start(true, vec![vec![vec![down]], vec![vec![up]]]);
        run.has_input();
        assert_eq!(run.next(), TerminalInput::Keys(vec![down]));

        run.switch
            .follow_paste(true)
            .expect("the console spells its keys");
        run.bytes.send(b"x".to_vec()).expect("the reader waits");
        run.has_input();
        assert_eq!(run.next(), TerminalInput::Bytes(b"x".to_vec()));

        run.bytes.send(b"yz".to_vec()).expect("the reader waits");
        run.switch
            .follow_paste(false)
            .expect("the console reports records again");
        assert_eq!(
            run.next(),
            TerminalInput::Bytes(b"yz".to_vec()),
            "what was typed ahead is handed on as text"
        );
        run.has_input();
        assert_eq!(run.next(), TerminalInput::Keys(vec![up]));

        let steps = run.ends();
        let asked = steps.iter().position(|step| *step == "ask").expect("asked");
        let given = steps
            .iter()
            .position(|step| *step == "give back")
            .expect("given back");
        assert!(steps[..asked].iter().all(|step| *step == "records"));
        assert_eq!(
            steps[asked + 1],
            "write",
            "the console is written right after it is asked: {steps:?}"
        );
        assert!(
            steps[asked + 2..given]
                .iter()
                .all(|step| matches!(*step, "bytes" | "lone half")),
            "only text is read while the console spells: {steps:?}"
        );
        assert!(
            steps[given + 1..].iter().all(|step| *step == "records"),
            "only records are read after: {steps:?}"
        );
    }

    /// The console is asked once for each change of what the application asked for, and nothing is
    /// asked of it when the state is the one it is in.
    #[test]
    fn a_console_is_asked_once_for_each_change_of_bracketed_paste() {
        let run = Run::start(true, Vec::new());
        run.switch
            .follow_paste(false)
            .expect("nothing to give back");
        run.switch.follow_paste(true).expect("spelled");
        run.switch.follow_paste(true).expect("already spelled");
        run.switch.follow_paste(false).expect("given back");
        run.switch.follow_paste(false).expect("already given back");
        run.switch.follow_paste(true).expect("spelled again");
        let changes: Vec<_> = run
            .ends()
            .into_iter()
            .filter(|step| !matches!(*step, "bytes" | "write" | "lone half"))
            .collect();
        assert_eq!(changes, ["ask", "give back", "ask"]);
    }

    /// KR-REQ-08.56: a console that spells its keys is written what that input needs at each entry
    /// into it, and at no other time. The entry is the same whichever asked for it, the application's
    /// bracketed paste or the session's refusal of the records, so a console that is given its
    /// records back and spells again is written again, and one that already spells is not.
    #[test]
    fn a_console_is_written_what_its_spelling_needs_at_each_entry_and_at_no_other_time() {
        let run = Run::start(true, Vec::new());
        run.switch
            .follow_paste(false)
            .expect("nothing to give back");
        run.switch.follow_paste(true).expect("spelled");
        run.switch.follow_paste(true).expect("already spelled");
        run.switch.follow_paste(false).expect("given back");
        run.switch.follow_paste(false).expect("already given back");
        run.switch.follow_paste(true).expect("spelled again");
        let steps: Vec<_> = run
            .ends()
            .into_iter()
            .filter(|step| !matches!(*step, "bytes" | "lone half"))
            .collect();
        assert_eq!(steps, ["ask", "write", "give back", "ask", "write"]);

        // The refusal of the records is an entry too, once, and a console that already spells for
        // the paste is not written again for it, nor the other way round.
        for paste_first in [false, true] {
            let run = Run::start(true, Vec::new());
            if paste_first {
                run.switch.follow_paste(true).expect("spelled for a paste");
            } else {
                run.switch.engage().expect("spelled for the refusal");
            }
            if paste_first {
                run.switch.engage().expect("already spelled");
            } else {
                run.switch
                    .follow_paste(true)
                    .expect("a paste's start asks nothing more");
            }
            let steps: Vec<_> = run
                .ends()
                .into_iter()
                .filter(|step| *step != "bytes")
                .collect();
            assert_eq!(steps, ["ask", "write"], "paste first: {paste_first}");
        }
    }

    /// A console that spells its keys and cannot be written what that input needs is not reported
    /// as spelling: it is given its records back, the answer is the write's failure, and the next
    /// change asks again.
    #[test]
    fn a_console_that_cannot_be_written_is_given_its_records_back_and_asked_again() {
        let down = key(u16::from(b'A'), u16::from(b'a'), true);
        let mut run = Run::start(true, vec![vec![vec![down]]]);
        run.mode
            .refuses_the_write
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(run.switch.follow_paste(true).is_err());
        assert!(run.switch.engage().is_err(), "the refusal asks again too");
        run.has_input();
        assert_eq!(
            run.next(),
            TerminalInput::Keys(vec![down]),
            "the reader goes on reading records"
        );
        run.mode
            .refuses_the_write
            .store(false, std::sync::atomic::Ordering::SeqCst);
        run.switch
            .follow_paste(true)
            .expect("the console takes the write now");
        let steps: Vec<_> = run
            .ends()
            .into_iter()
            .filter(|step| !matches!(*step, "bytes" | "records"))
            .collect();
        assert_eq!(
            steps,
            [
                "ask",
                "write",
                "give back",
                "ask",
                "write",
                "give back",
                "ask",
                "write"
            ]
        );
    }

    /// A console the session refused the records of is asked to spell its keys for good: the end of
    /// bracketed paste does not give it records the session cannot take, and it is asked to spell
    /// once, whichever of the two reasons came first.
    #[test]
    fn a_console_asked_to_spell_for_the_sessions_refusal_stays_spelled_when_paste_ends() {
        for refusal_first in [false, true] {
            let mut run = Run::start(true, Vec::new());
            if refusal_first {
                run.switch.engage().expect("spelled for the refusal");
            }
            run.switch
                .follow_paste(true)
                .expect("a paste's start asks nothing more");
            if !refusal_first {
                run.switch.engage().expect("spelled for the refusal");
            }
            run.switch
                .follow_paste(false)
                .expect("a paste's end gives nothing back");
            run.bytes.send(b"x".to_vec()).expect("the reader waits");
            run.has_input();
            assert_eq!(run.next(), TerminalInput::Bytes(b"x".to_vec()));
            let steps = run.ends();
            assert_eq!(times(&steps, "give back"), 0, "{steps:?}");
            assert_eq!(times(&steps, "ask"), 1, "{steps:?}");
        }
    }

    /// A console that will not spell its keys goes on being read as records while the application
    /// has bracketed paste on, and the refusal is said.
    #[test]
    fn a_console_that_will_not_spell_goes_on_being_read_as_records_while_paste_is_on() {
        let down = key(u16::from(b'A'), u16::from(b'a'), true);
        let mut run = Run::start(false, vec![vec![vec![down]]]);
        assert!(run.switch.follow_paste(true).is_err());
        run.has_input();
        assert_eq!(run.next(), TerminalInput::Keys(vec![down]));
        run.switch
            .follow_paste(false)
            .expect("a console that was never spelled has nothing to give back");
        let steps = run.ends();
        assert_eq!(times(&steps, "give back"), 0, "{steps:?}");
    }

    /// What the reader believes of the console is what the console's input mode says, not what the
    /// change answered: a console that takes the call and keeps its mode is read as records and the
    /// answer says it did not spell, and the next change asks again.
    #[test]
    fn a_console_whose_mode_does_not_show_its_keys_spelled_is_read_as_records() {
        let down = key(u16::from(b'A'), u16::from(b'a'), true);
        let mut run = Run::start(true, vec![vec![vec![down]]]);
        run.mode
            .keeps_its_mode
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(run.switch.follow_paste(true).is_err());
        run.has_input();
        assert_eq!(run.next(), TerminalInput::Keys(vec![down]));
        assert!(
            run.switch.follow_paste(true).is_err(),
            "asked again at the next change, and the mode still does not show it"
        );
        let steps = run.ends();
        assert_eq!(times(&steps, "ask"), 2, "{steps:?}");
        assert!(
            !steps.contains(&"bytes"),
            "no byte was read from a console whose mode shows no spelling: {steps:?}"
        );
    }

    /// A console that answers the change that gives its keys back as records and keeps its mode
    /// still spells them: its text is still read as text, and the answer says so.
    #[test]
    fn a_console_whose_mode_still_shows_its_keys_spelled_is_read_as_text() {
        let mut run = Run::start(true, Vec::new());
        run.switch.follow_paste(true).expect("spelled");
        run.mode
            .keeps_its_mode
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(run.switch.follow_paste(false).is_err());
        run.bytes.send(b"x".to_vec()).expect("the reader waits");
        run.has_input();
        assert_eq!(run.next(), TerminalInput::Bytes(b"x".to_vec()));
        run.mode
            .keeps_its_mode
            .store(false, std::sync::atomic::Ordering::SeqCst);
        run.switch
            .follow_paste(false)
            .expect("the console takes the change");
        assert_eq!(times(&run.ends(), "give back"), 2);
    }

    /// A reader that cannot read the console's mode says so and believes what it did before.
    #[test]
    fn a_console_whose_mode_cannot_be_read_leaves_the_reader_as_it_was() {
        let mut run = Run::start(true, Vec::new());
        run.mode
            .unreadable
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(run.switch.follow_paste(true).is_err());
        run.mode
            .unreadable
            .store(false, std::sync::atomic::Ordering::SeqCst);
        run.switch
            .follow_paste(true)
            .expect("the console shows its keys spelled");
        run.bytes.send(b"x".to_vec()).expect("the reader waits");
        run.has_input();
        assert_eq!(run.next(), TerminalInput::Bytes(b"x".to_vec()));
    }

    /// A console that keeps having text when the application turns bracketed paste off is not given
    /// the records back while it does: the change is refused, so the answer does not wait on a
    /// flood, and the text goes on being read and handed on, none of it lost. The change is made on
    /// the next ask, once the console has no more.
    #[test]
    fn a_flood_of_typed_ahead_text_puts_the_change_off_without_losing_any() {
        let flood = usize::try_from(DRAINS_BEFORE_THE_CHANGE_WAITS).expect("a small number") + 1;
        let mut run = Run::start(true, Vec::new());
        run.switch.follow_paste(true).expect("spelled");
        for _ in 0..flood {
            run.bytes.send(b"t".to_vec()).expect("the reader waits");
        }
        assert!(
            run.switch.follow_paste(false).is_err(),
            "the console kept having text"
        );
        let mut text = Vec::new();
        while text.len() < flood {
            run.has_input();
            if let TerminalInput::Bytes(bytes) = run.next() {
                text.extend(bytes);
            }
        }
        assert_eq!(text, vec![b't'; flood], "none of it is lost");
        run.switch
            .follow_paste(false)
            .expect("the console has no more");
        assert_eq!(times(&run.ends(), "give back"), 1);
    }

    /// A console that would not spell its keys goes on being read as records.
    #[test]
    fn a_console_that_will_not_spell_its_keys_goes_on_being_read_as_records() {
        let down = key(u16::from(b'A'), u16::from(b'a'), true);
        let mut run = Run::start(false, vec![vec![vec![down]]]);
        assert!(run.switch.engage().is_err());
        run.has_input();
        assert_eq!(run.next(), TerminalInput::Keys(vec![down]));
        let steps = run.ends();
        assert!(
            !steps.contains(&"bytes"),
            "no byte was read from a console that did not spell: {steps:?}"
        );
    }

    /// A switch asked of a reader that has ended fails at once and does not wait for it.
    #[test]
    fn a_reader_that_has_ended_cannot_be_asked() {
        let mut run = Run::start(true, Vec::new());
        assert!(!run.stops().still_running, "the reader ended");
        assert!(run.switch.engage().is_err());
    }

    /// A console that keeps having input is read a few times and then the request that has waited
    /// is heard, before the input that is still there.
    #[test]
    fn a_console_that_never_stops_having_input_cannot_keep_a_request_from_being_heard() {
        let reads = READS_BEFORE_A_REQUEST + 6;
        let run = Run::started(true, Vec::new(), Vec::new(), true, true);
        for _ in 0..reads {
            run.has_input();
        }
        // The request goes in behind all of it, and then the reader is let go.
        std::thread::scope(|scope| {
            let asking = scope.spawn(|| run.switch.engage());
            run.woke.recv().expect("the switch woke the reader");
            run.go.send(()).expect("the reader waits");
            asking
                .join()
                .expect("the switch ended")
                .expect("the request was heard");
        });
        let steps = run.ends();
        let asked = steps.iter().position(|step| *step == "ask").expect("asked");
        assert_eq!(
            steps[..asked]
                .iter()
                .filter(|step| **step == "records")
                .count(),
            usize::try_from(READS_BEFORE_A_REQUEST).expect("a small number"),
            "the request was heard after that many reads of the console in a row, with input \
             still waiting: {steps:?}"
        );
    }

    /// A request the reader did not begin on in time is withdrawn, so that it does not switch the
    /// console after the attachment has been told it could not.
    #[test]
    fn a_request_that_timed_out_does_not_take_effect_later() {
        // The wake never reaches the reader, as if it were busy with something else.
        let run = Run::started(true, Vec::new(), Vec::new(), false, false);
        assert!(run.switch.engage().is_err(), "nobody answered");
        // The reader hears the wake late.
        run.wakes.send(Woken::Asked).expect("the reader waits");
        let steps = run.ends();
        assert!(
            !steps.contains(&"ask"),
            "the console was asked after the request was withdrawn: {steps:?}"
        );
    }

    /// Makes `change` of the switch while the reader, held inside the call the run was started
    /// with, has begun on the request: the switch gives up waiting, and says so.
    fn change_the_reader_does_not_finish_in_time(
        switch: &InputSwitch,
        held: &mpsc::Receiver<()>,
        change: impl Fn(&InputSwitch) -> Result<()> + Sync,
    ) -> Result<()> {
        std::thread::scope(|scope| {
            let asking = scope.spawn(|| change(switch));
            held.recv().expect("the reader began on the request");
            asking.join().expect("the switch ended")
        })
    }

    /// A spelling the reader makes after the switch gave up waiting for it is a spelling all the
    /// same: the next change is decided from where the console stands, so that the end of bracketed
    /// paste gives the console its records back.
    #[test]
    fn a_spelling_made_after_the_switch_gave_up_is_known_to_the_next_change() {
        let mut run = Run::paused("held", Vec::new(), Vec::new());
        assert!(
            change_the_reader_does_not_finish_in_time(&run.switch, &run.held, |switch| switch
                .follow_paste(true))
            .is_err(),
            "the reader did not answer in time"
        );
        run.release.send(()).expect("the reader is held");
        // The reader has finished the request once it reads what the console spells.
        run.bytes.send(b"x".to_vec()).expect("the reader waits");
        run.has_input();
        assert_eq!(run.next(), TerminalInput::Bytes(b"x".to_vec()));
        assert!(
            run.mode.spelled.load(std::sync::atomic::Ordering::SeqCst),
            "the console spells its keys, as the reader made it"
        );
        run.switch
            .follow_paste(false)
            .expect("the console is given its records back");
        assert!(
            !run.mode.spelled.load(std::sync::atomic::Ordering::SeqCst),
            "the end of bracketed paste gave the console its records back"
        );
        let steps = run.ends();
        assert_eq!(times(&steps, "give back"), 1, "{steps:?}");
    }

    /// A return to records that the reader makes after the switch gave up waiting for it is a return
    /// all the same: the next paste has the console spell its keys again.
    #[test]
    fn a_return_to_records_made_after_the_switch_gave_up_is_known_to_the_next_change() {
        let down = key(u16::from(b'A'), u16::from(b'a'), true);
        let mut run = Run::paused("bytes", vec![vec![vec![down]]], Vec::new());
        run.switch.follow_paste(true).expect("spelled");
        assert!(
            change_the_reader_does_not_finish_in_time(&run.switch, &run.held, |switch| switch
                .follow_paste(false))
            .is_err(),
            "the reader did not answer in time"
        );
        run.release.send(()).expect("the reader is held");
        // The reader has finished the request once it reads the console's records again.
        run.has_input();
        assert_eq!(run.next(), TerminalInput::Keys(vec![down]));
        run.switch
            .follow_paste(true)
            .expect("the console spells its keys again");
        assert!(
            run.mode.spelled.load(std::sync::atomic::Ordering::SeqCst),
            "the next paste had the console spell its keys"
        );
        let steps = run.ends();
        assert_eq!(times(&steps, "ask"), 2, "{steps:?}");
        assert_eq!(times(&steps, "write"), 2, "{steps:?}");
    }

    /// The answer of a request the switch gave up on is the answer to that request: the one that
    /// follows it is answered by the reader's own answer to it.
    #[test]
    fn the_answer_of_a_request_given_up_on_is_not_taken_for_the_answer_of_the_next() {
        let down = key(u16::from(b'A'), u16::from(b'a'), true);
        let mut run = Run::paused("held", vec![vec![vec![down]]], Vec::new());
        run.mode
            .refuses_the_write
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(
            change_the_reader_does_not_finish_in_time(&run.switch, &run.held, |switch| switch
                .follow_paste(true))
            .is_err(),
            "the reader did not answer in time"
        );
        run.release.send(()).expect("the reader is held");
        // The reader has finished the request, with the write's refusal, once it reads the
        // console's records again.
        run.has_input();
        assert_eq!(run.next(), TerminalInput::Keys(vec![down]));
        run.mode
            .refuses_the_write
            .store(false, std::sync::atomic::Ordering::SeqCst);
        run.switch
            .follow_paste(true)
            .expect("the console takes the write now, and the answer is the reader's own");
        assert!(run.mode.spelled.load(std::sync::atomic::Ordering::SeqCst));
        run.ends();
    }

    /// A change asked while the reader has still not answered the request the switch gave up on
    /// fails and changes nothing: the console is neither asked nor given back, and the request
    /// that is outstanding is not forgotten, so that once the reader has answered it the next
    /// change is decided from where the console stands.
    #[test]
    fn a_change_asked_while_the_reader_is_still_silent_changes_nothing_and_keeps_the_request() {
        let mut run = Run::paused("held", Vec::new(), Vec::new());
        assert!(
            change_the_reader_does_not_finish_in_time(&run.switch, &run.held, |switch| switch
                .follow_paste(true))
            .is_err(),
            "the reader did not answer in time"
        );
        // The reader is still held inside the request, so it has not answered.
        let before = run.steps.lock().expect("steps").clone();
        assert!(
            run.switch.follow_paste(false).is_err(),
            "the reader has not answered the request before, so nothing is decided"
        );
        let after = run.steps.lock().expect("steps").clone();
        assert_eq!(after, before, "the console was not touched: {after:?}");
        assert_eq!(times(&after, "give back"), 0, "{after:?}");
        run.release.send(()).expect("the reader is held");
        // The reader has finished the first request once it reads what the console spells.
        run.bytes.send(b"x".to_vec()).expect("the reader waits");
        run.has_input();
        assert_eq!(run.next(), TerminalInput::Bytes(b"x".to_vec()));
        assert!(
            run.mode.spelled.load(std::sync::atomic::Ordering::SeqCst),
            "the console spells its keys, as the reader made it"
        );
        run.switch
            .follow_paste(false)
            .expect("the reader has answered, and the console is given its records back");
        assert!(
            !run.mode.spelled.load(std::sync::atomic::Ordering::SeqCst),
            "the request the switch had given up on was kept, so the end of bracketed paste gave \
             the console its records back"
        );
        let steps = run.ends();
        assert_eq!(times(&steps, "give back"), 1, "{steps:?}");
    }

    /// A console whose write failed and whose records could not be given back spells its keys
    /// without what that input needs. A request that comes after that is not answered as done: it
    /// writes the console again, whichever of the two reasons asked.
    #[test]
    fn a_console_that_could_neither_be_written_nor_given_back_is_written_by_the_next_request() {
        use std::sync::atomic::Ordering::SeqCst;

        for engages in [false, true] {
            let run = Run::start(true, Vec::new());
            run.mode.refuses_the_write.store(true, SeqCst);
            run.mode.fails_to_give_back.store(true, SeqCst);
            let first = if engages {
                run.switch.engage()
            } else {
                run.switch.follow_paste(true)
            };
            assert!(first.is_err(), "the write failed");
            assert!(
                run.mode.spelled.load(SeqCst),
                "the console could not be given its records back"
            );
            run.mode.refuses_the_write.store(false, SeqCst);
            run.mode.fails_to_give_back.store(false, SeqCst);
            let next = if engages {
                run.switch.engage()
            } else {
                run.switch.follow_paste(true)
            };
            next.expect("the console takes the write now");
            let steps: Vec<_> = run
                .ends()
                .into_iter()
                .filter(|step| *step != "bytes")
                .collect();
            assert_eq!(
                steps,
                ["ask", "write", "give back", "ask", "write"],
                "refusal: {engages}"
            );
        }
    }

    /// A read of the console's text that made none says nothing of what the console holds behind
    /// it: the records it passed over, or the first half of a character it held back, are not the
    /// end of the queue. The text behind it is handed on before the console is given back.
    #[test]
    fn a_read_that_made_no_text_does_not_end_the_text_the_console_holds() {
        let mut run = Run::start(true, Vec::new());
        run.switch.follow_paste(true).expect("spelled");
        run.bytes.send(Vec::new()).expect("the reader waits");
        run.bytes.send(b"ab".to_vec()).expect("the reader waits");
        run.switch
            .follow_paste(false)
            .expect("the console is given its records back");
        assert_eq!(
            run.handed_so_far(),
            [TerminalInput::Bytes(b"ab".to_vec())],
            "the text behind the empty read was handed on before the answer"
        );
        let steps = run.ends();
        assert_eq!(times(&steps, "give back"), 1, "{steps:?}");
        let given_back = steps.iter().position(|step| *step == "give back");
        let last_read = steps.iter().rposition(|step| *step == "bytes");
        assert!(
            given_back > last_read,
            "the console is given back after its text is read: {steps:?}"
        );
    }

    /// A first half of a character that no second half followed is handed on as the replacement
    /// character once the console holds nothing more, before the console is given back, and is not
    /// kept for the next time the console spells its keys.
    #[test]
    fn a_first_half_with_no_second_half_is_handed_on_before_the_console_is_given_back() {
        let mut run = Run::start(true, Vec::new());
        run.switch.follow_paste(true).expect("spelled");
        *run.mode.lone_half.lock().expect("the half") = Some("\u{fffd}".as_bytes().to_vec());
        run.bytes.send(Vec::new()).expect("the reader waits");
        run.switch
            .follow_paste(false)
            .expect("the console is given its records back");
        assert_eq!(
            run.handed_so_far(),
            [TerminalInput::Bytes("\u{fffd}".as_bytes().to_vec())]
        );
        let steps = run.ends();
        assert_eq!(times(&steps, "give back"), 1, "{steps:?}");
        let half = steps.iter().position(|step| *step == "lone half");
        let given_back = steps.iter().position(|step| *step == "give back");
        assert!(
            half.is_some() && half < given_back,
            "the half was taken from the console before the console was given back: {steps:?}"
        );
    }

    /// The first half of a character that waited for its second in vain is the replacement
    /// character, once.
    #[test]
    fn a_first_half_that_waited_in_vain_is_the_replacement_character() {
        let mut carry = None;
        assert_eq!(utf8_of_console_text(&[0x0061, 0xd83d], &mut carry), b"a");
        assert_eq!(
            text_of_a_lone_half(&mut carry),
            "\u{fffd}".as_bytes().to_vec()
        );
        assert_eq!(carry, None);
        assert!(text_of_a_lone_half(&mut carry).is_empty());
    }

    /// What a read of the console prints names its kind and nothing a person typed or did.
    #[test]
    fn a_read_of_the_console_prints_no_key_and_no_position() {
        let keys = ConsoleRead::Keys(vec![key(0x51, 0x20ac, true)]);
        let mouse = ConsoleRead::Mouse(crate::mouse::MouseRecord {
            column: 9876,
            row: 5432,
            buttons: 1,
            control_keys: 0,
            flags: 0,
        });
        for read in [keys, mouse] {
            let printed = format!("{read:?}");
            for text in ["8364", "9876", "5432"] {
                assert!(!printed.contains(text), "{printed}");
            }
        }
    }

    /// Requests one after another are each answered: the reader has finished with one before the
    /// answer to it can be heard, so that the next is not taken for it.
    #[test]
    fn requests_one_after_another_are_each_answered() {
        let run = Run::start(true, Vec::new());
        for round in 0..2000 {
            run.switch
                .engage()
                .unwrap_or_else(|error| panic!("request {round} was not answered: {error}"));
        }
        let steps = run.ends();
        assert_eq!(
            steps.iter().filter(|step| **step == "ask").count(),
            1,
            "a console that spells its keys is asked once"
        );
    }

    /// The first half of a character the reader holds when it switches is handed on, to be dropped
    /// and counted with the records already read, and not lost without a trace.
    #[test]
    fn a_half_held_at_the_switch_is_handed_on_to_be_counted() {
        let half = key(0, 0xd83d, true);
        let mut run = Run::started(true, Vec::new(), vec![half], true, false);
        run.switch.engage().expect("the console spells its keys");
        assert_eq!(run.next(), TerminalInput::Keys(vec![half]));
        run.ends();
    }

    /// A reader held between its wait and its read of the console when the stop is made reads
    /// nothing after it, and the stop says the reader was still running.
    #[test]
    fn a_reader_held_before_a_read_when_the_stop_is_made_does_not_read() {
        let down = key(u16::from(b'A'), u16::from(b'a'), true);
        let mut run = Run::paused("wait", vec![vec![vec![down]]], Vec::new());
        run.has_input();
        run.held.recv().expect("the reader is held after its wait");
        let stopped = run.stop.take().expect("the stop is made once").stop();
        assert!(
            stopped.still_running,
            "a reader held inside a call has not ended when the wait is over"
        );
        run.release.send(()).expect("the reader is held");
        let (handed, steps) = run.handed_on_until_it_ends();
        assert!(
            !steps.contains(&"records"),
            "the console was read after the stop: {steps:?}"
        );
        assert!(handed.is_empty(), "something was handed on: {handed:?}");
    }

    /// A reader held between its read of the console and its send when the stop is made sends
    /// nothing after it.
    #[test]
    fn a_reader_held_before_a_send_when_the_stop_is_made_sends_nothing() {
        let down = key(u16::from(b'A'), u16::from(b'a'), true);
        let mut run = Run::paused("records", vec![vec![vec![down]]], Vec::new());
        run.has_input();
        run.held.recv().expect("the reader is held after its read");
        let stopped = run.stop.take().expect("the stop is made once").stop();
        assert!(stopped.still_running);
        run.release.send(()).expect("the reader is held");
        let (handed, _) = run.handed_on_until_it_ends();
        assert!(
            handed.is_empty(),
            "a record read at the stop was handed on after it: {handed:?}"
        );
    }

    /// A reader that ends while the stop waits for it is seen to end, and what it had read and not
    /// sent is what the stop has of it, so that it can be counted.
    #[test]
    fn a_reader_that_ends_while_the_stop_waits_leaves_what_it_read_and_did_not_send() {
        let down = key(u16::from(b'A'), u16::from(b'a'), true);
        let mut run = Run::paused("records", vec![vec![vec![down]]], Vec::new());
        run.has_input();
        run.held.recv().expect("the reader is held after its read");
        let stop = run.stop.take().expect("the stop is made once");
        let stopped = std::thread::scope(|scope| {
            let stopping = scope.spawn(move || stop.stop_within(LIVENESS));
            run.stopping.recv().expect("the stop woke the reader");
            run.release.send(()).expect("the reader is held");
            stopping.join().expect("the stop ended")
        });
        assert!(
            !stopped.still_running,
            "the reader ended while the stop waited"
        );
        assert_eq!(stopped.left, vec![TerminalInput::Keys(vec![down])]);
        let (handed, _) = run.handed_on_until_it_ends();
        assert!(handed.is_empty(), "something was handed on: {handed:?}");
    }

    /// The first half of a character that the reader holds when it ends is what it leaves, as at
    /// the switch.
    #[test]
    fn the_half_of_a_character_the_reader_holds_at_the_stop_is_left() {
        let half = key(0, 0xd83d, true);
        let mut run = Run::started(true, Vec::new(), vec![half], true, false);
        let stopped = run.stops();
        assert!(!stopped.still_running);
        assert_eq!(stopped.left, vec![TerminalInput::Keys(vec![half])]);
    }

    /// A request the reader hears at the stop is not made: the console would be asked to spell its
    /// keys after the stop, when the modes are the person's again.
    #[test]
    fn a_request_the_reader_hears_at_the_stop_is_not_made() {
        let mut run = Run::paused("wait", Vec::new(), Vec::new());
        let stop = run.stop.take().expect("the stop is made once");
        let asked = std::thread::scope(|scope| {
            let asking = scope.spawn(|| run.switch.engage());
            run.held.recv().expect("the reader is held after its wait");
            assert!(stop.stop().still_running);
            run.release.send(()).expect("the reader is held");
            asking.join().expect("the switch ended")
        });
        let (_, steps) = run.handed_on_until_it_ends();
        assert!(
            !steps.contains(&"ask"),
            "the console was asked after the stop: {steps:?}"
        );
        assert!(asked.is_err(), "the switch was told the reader is gone");
    }

    /// A request the reader has begun on when the stop is made is not carried through: it neither
    /// hands on the half of a character it holds nor asks the console, which would change the mode
    /// the person's terminal has been given back.
    #[test]
    fn a_request_the_reader_has_begun_on_is_not_carried_through_after_the_stop() {
        let half = key(0, 0xd83d, true);
        // With a half of a character to hand on, and with none: the console is not asked either way.
        for held in [vec![half], Vec::new()] {
            let mut run = Run::paused("held", Vec::new(), held);
            let stop = run.stop.take().expect("the stop is made once");
            let asked = std::thread::scope(|scope| {
                let asking = scope.spawn(|| run.switch.engage());
                run.held
                    .recv()
                    .expect("the reader is held with the request begun");
                assert!(stop.stop().still_running);
                run.release.send(()).expect("the reader is held");
                asking.join().expect("the switch ended")
            });
            let (handed, steps) = run.handed_on_until_it_ends();
            assert!(
                !steps.contains(&"ask"),
                "the console was asked after the stop: {steps:?}"
            );
            assert!(handed.is_empty(), "something was handed on: {handed:?}");
            assert!(asked.is_err(), "the switch was told the reader is gone");
        }
    }

    /// The text a reader read and did not send when the stop was made is what it left, as the
    /// records are.
    #[test]
    fn text_a_reader_read_and_did_not_send_at_the_stop_is_left() {
        let mut run = Run::paused("bytes", Vec::new(), Vec::new());
        run.switch.engage().expect("the console spells its keys");
        run.bytes.send(b"x".to_vec()).expect("the reader waits");
        run.has_input();
        run.held.recv().expect("the reader is held after its read");
        let stop = run.stop.take().expect("the stop is made once");
        let stopped = std::thread::scope(|scope| {
            let stopping = scope.spawn(move || stop.stop_within(LIVENESS));
            run.stopping.recv().expect("the stop woke the reader");
            run.release.send(()).expect("the reader is held");
            stopping.join().expect("the stop ended")
        });
        assert!(!stopped.still_running);
        assert_eq!(stopped.left, vec![TerminalInput::Bytes(b"x".to_vec())]);
        let (handed, _) = run.handed_on_until_it_ends();
        assert!(handed.is_empty(), "something was handed on: {handed:?}");
    }

    /// What the reader took and could not send, because nobody receives it any more, is what it
    /// leaves, and the reader ends by itself: every run of a read, the first among them; the text
    /// it read; and the half of a character it holds for a request.
    #[test]
    fn what_a_reader_could_not_send_to_a_receiver_that_is_gone_is_left() {
        let one = key(u16::from(b'A'), u16::from(b'a'), true);
        let two = key(u16::from(b'B'), u16::from(b'b'), true);
        let half = key(0, 0xd83d, true);

        // Two runs of one read.
        let mut run = Run::start(true, vec![vec![vec![one], vec![two]]]);
        run.input.close();
        run.has_input();
        run.waits_for_the_reader_to_end();
        let stopped = run.stops();
        assert!(!stopped.still_running);
        assert_eq!(
            stopped.left,
            vec![
                TerminalInput::Keys(vec![one]),
                TerminalInput::Keys(vec![two])
            ]
        );

        // The text of a console that spells its keys.
        let mut run = Run::start(true, Vec::new());
        run.switch.engage().expect("the console spells its keys");
        run.input.close();
        run.bytes.send(b"x".to_vec()).expect("the reader waits");
        run.has_input();
        run.waits_for_the_reader_to_end();
        let stopped = run.stops();
        assert_eq!(stopped.left, vec![TerminalInput::Bytes(b"x".to_vec())]);

        // The half of a character handed on for a request: the request is not carried through.
        let mut run = Run::started(true, Vec::new(), vec![half], true, false);
        run.input.close();
        assert!(run.switch.engage().is_err(), "the reader ended unasked");
        run.waits_for_the_reader_to_end();
        let stopped = run.stops();
        assert_eq!(stopped.left, vec![TerminalInput::Keys(vec![half])]);
        assert!(!run.steps.lock().expect("steps").contains(&"ask"));
    }

    /// A stop that asked to cancel a read of the console says so, even when the reader ended: the
    /// console gives the next key to a read that was cancelled.
    #[test]
    fn a_stop_that_asked_to_cancel_a_read_says_so() {
        let down = key(u16::from(b'A'), u16::from(b'a'), true);
        let mut run = Run::paused("records", vec![vec![vec![down]]], Vec::new());
        run.finds_a_read
            .store(true, std::sync::atomic::Ordering::SeqCst);
        run.has_input();
        run.held.recv().expect("the reader is held after its read");
        let stop = run.stop.take().expect("the stop is made once");
        let stopped = std::thread::scope(|scope| {
            let stopping = scope.spawn(move || stop.stop_within(LIVENESS));
            run.cancelled
                .recv()
                .expect("the stop asked to cancel a read");
            run.release.send(()).expect("the reader is held");
            stopping.join().expect("the stop ended")
        });
        assert!(!stopped.still_running, "the reader ended once released");
        assert!(stopped.cancel_asked, "the stop asked to cancel a read");
    }

    /// A stop that asked to cancel and found no read to cancel does not say it asked for one: the
    /// reader was between two calls, and no key is at risk.
    #[test]
    fn a_stop_that_found_no_read_to_cancel_does_not_say_a_cancel_was_asked() {
        let down = key(u16::from(b'A'), u16::from(b'a'), true);
        let mut run = Run::paused("records", vec![vec![vec![down]]], Vec::new());
        run.has_input();
        run.held.recv().expect("the reader is held after its read");
        let stop = run.stop.take().expect("the stop is made once");
        let stopped = std::thread::scope(|scope| {
            let stopping = scope.spawn(move || stop.stop_within(LIVENESS));
            run.cancelled
                .recv()
                .expect("the stop asked to cancel a read");
            run.release.send(()).expect("the reader is held");
            stopping.join().expect("the stop ended")
        });
        assert!(!stopped.still_running);
        assert!(!stopped.cancel_asked, "there was no read to cancel");

        // A reader that ends at once has no cancel asked of it.
        let mut run = Run::start(true, Vec::new());
        assert!(!run.stops().cancel_asked);
    }

    /// A console whose layout names another key for a NUL stores a lone record with no character on
    /// that key, with Ctrl held, or on no key. It is text whatever key it is: a record taken off the
    /// queue as if it made none is the key the person typed, lost. The console's mapping is
    /// `VkKeyScanW(0)` there (the virtual key in the low byte, Shift, Ctrl and Alt in the high one),
    /// and a console stores the record with those modifiers or with the key's own.
    #[test]
    fn a_nul_by_a_mapping_that_names_ctrl_alt_q_is_text() {
        // The mapping 0x0651.
        assert!(key_can_make_text(&stored(0x51, CONTROL | LEFT_ALT)));
        assert!(key_can_make_text(&stored(0x51, CONTROL)), "Ctrl only");
        assert!(
            key_can_make_text(&stored(0x51, RIGHT_CONTROL)),
            "right Ctrl"
        );
    }

    #[test]
    fn a_nul_by_a_mapping_that_names_vk_oem_3_is_text() {
        // The key a Japanese layout names, with Ctrl and with Ctrl and Shift.
        assert!(key_can_make_text(&stored(0xc0, CONTROL)));
        assert!(key_can_make_text(&stored(0xc0, CONTROL | SHIFT)));
    }

    #[test]
    fn a_nul_by_no_mapping_is_text() {
        // The record a console stores for a layout with no NUL key: virtual key 0xff, with Shift,
        // Ctrl and Alt held.
        assert!(key_can_make_text(&stored(0xff, SHIFT | CONTROL | LEFT_ALT)));
    }

    #[test]
    fn a_nul_on_the_keys_of_a_us_layout_is_text() {
        // The '2' key with Ctrl and Shift (Ctrl+@ and Ctrl+Space as the console stores them), the
        // space bar and any other key with Ctrl and no character.
        assert!(key_can_make_text(&stored(0x32, CONTROL | SHIFT)));
        assert!(key_can_make_text(&stored(0x20, CONTROL)));
        assert!(key_can_make_text(&stored(0x41, CONTROL)));
    }

    /// The records the console keeps that a read of its text passes over stay off the queue: a key
    /// going down with no character and without Ctrl held, and a modifier or a lock, Ctrl's own
    /// record among them.
    #[test]
    fn a_key_with_no_character_that_is_no_nul_is_not_text() {
        // Without Ctrl held, whatever else is.
        for held in [0, SHIFT, LEFT_ALT, SHIFT | LEFT_ALT] {
            assert!(
                !key_can_make_text(&stored(0x51, held)),
                "a key with no character, held {held:#x}"
            );
        }
        assert!(!key_can_make_text(&stored(0x32, 0)), "the '2' key alone");
        // A key coming up with Ctrl still held: the release of a letter of a Ctrl chord, and the
        // release of the NUL's own key. The console keeps these as records.
        for (virtual_key, unicode) in [(0x32, 0), (0x20, 0), (0x5a, 0x1a)] {
            assert!(
                !key_can_make_text(&KeyRecord {
                    key_down: false,
                    unicode,
                    control_keys: CONTROL,
                    ..key(virtual_key, 0, false)
                }),
                "a key coming up with Ctrl held, {virtual_key:#x}"
            );
        }
        // Another key is not a Ctrl key: the right Alt without Ctrl.
        assert!(!key_can_make_text(&stored(0x51, 0x01)), "the right Alt");
        // A modifier or a lock, with Ctrl held (Ctrl's own record has it held).
        for modifier in [
            0x10, 0x11, 0x12, 0x5b, 0x5c, 0x14, 0x90, 0x91, 0xa0, 0xa1, 0xa2, 0xa3, 0xa4, 0xa5,
        ] {
            assert!(
                !key_can_make_text(&stored(modifier, CONTROL | SHIFT)),
                "{modifier:#x}"
            );
        }
    }

    /// The text a console spells is UTF-8 whatever the console's code page: a NUL stays, a character
    /// outside the basic plane that a read ends in the middle of is joined with its second half, and
    /// a unit that is no part of a character is replaced.
    #[test]
    fn the_text_a_console_spells_is_utf8() {
        let mut carry = None;
        assert_eq!(
            utf8_of_console_text(&[0x0000, 0x0061, 0x00e9, 0x20ac], &mut carry),
            "\0a\u{e9}\u{20ac}".as_bytes()
        );
        assert_eq!(utf8_of_console_text(&[0x0061, 0xd83d], &mut carry), b"a");
        assert_eq!(carry, Some(0xd83d));
        assert_eq!(
            utf8_of_console_text(&[0xde00, 0x0062], &mut carry),
            "\u{1f600}b".as_bytes()
        );
        assert_eq!(carry, None);
        assert_eq!(
            utf8_of_console_text(&[0xde00], &mut carry),
            "\u{fffd}".as_bytes()
        );
    }

    /// The record the console stores for a NUL, as a key going down with no character.
    fn stored(virtual_key: u16, control_keys: u32) -> KeyRecord {
        KeyRecord {
            control_keys,
            ..key(virtual_key, 0, true)
        }
    }

    const CONTROL: u32 = 0x08;
    const RIGHT_CONTROL: u32 = 0x04;
    const LEFT_ALT: u32 = 0x02;
    const SHIFT: u32 = 0x10;

    /// A key going down with no character makes text only when Ctrl is held and it is no modifier or
    /// lock, and a key coming up makes none unless it is an Alt coming up with a composed character.
    #[test]
    fn only_a_key_the_console_reads_as_text_makes_text() {
        // What the console stores for Ctrl+Space and Ctrl+@ on a US layout: the '2' key, with Ctrl and
        // Shift.
        let nul = stored(0x32, CONTROL | SHIFT);
        assert!(key_can_make_text(&nul), "the NUL");
        assert!(
            !key_can_make_text(&KeyRecord {
                control_keys: 0,
                ..nul
            }),
            "the same key without Ctrl"
        );
        // Keys the console keeps as records that a read of its text passes over.
        for none in [
            0x10, 0x11, 0x12, 0x5b, 0x14, 0x90, 0x5d, 0x7c, 0xaf, 0xe7, 0xff,
        ] {
            assert!(!key_can_make_text(&key(none, 0, true)), "{none:#x}");
        }
        assert!(key_can_make_text(&key(0, 0x61, true)), "a character");
        assert!(
            !key_can_make_text(&key(0x41, 0x61, false)),
            "a character coming up"
        );
        assert!(
            key_can_make_text(&key(0x12, 0x00e9, false)),
            "an Alt coming up with the character composed on the keypad"
        );
        assert!(!key_can_make_text(&key(0x12, 0, false)), "an Alt");
    }
}

/// The stop of a Unix reader: the thread waits for the terminal and a pipe together, so the stop
/// wakes it wherever it is, and it has ended when the stop returns.
#[cfg(all(test, unix))]
mod unix_stop {
    use std::io::{Read as _, Write as _};

    use super::{InputStop, TerminalInput, read_until_woken};

    /// A bound for a wait that ends at once when the code is right, so that a case that fails ends
    /// with a message and not with a hang. Nothing is decided by how much of it passes.
    const HANG_GUARD: std::time::Duration = std::time::Duration::from_secs(60);

    /// The next read the reader handed on, if one comes.
    fn next_read(
        input: &mut tokio::sync::mpsc::UnboundedReceiver<TerminalInput>,
    ) -> Option<TerminalInput> {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("a runtime")
            .block_on(async { tokio::time::timeout(HANG_GUARD, input.recv()).await })
            .ok()
            .flatten()
    }

    /// A reader of a terminal that is a pipe has ended when its stop returns, and the key typed after
    /// that is the next reader's: nothing of the reader is left that could take it.
    #[test]
    fn a_stopped_reader_has_ended_when_the_stop_returns_and_leaves_the_next_key_alone() {
        let (terminal, typed) = rustix::pipe::pipe().expect("a pipe");
        let terminal = std::fs::File::from(terminal);
        let mut next_reader = terminal.try_clone().expect("a duplicate");
        let mut typed = std::fs::File::from(typed);
        let switch = super::InputSwitch::new(|| Ok(()), || Ok(()), || Ok(()));
        let (mut input, stop) = super::spawn_input_reader(terminal, &switch).expect("a reader");

        // It is reading: a key typed before the stop is handed on.
        typed.write_all(b"a").expect("types a key");
        assert_eq!(
            next_read(&mut input),
            Some(TerminalInput::Bytes(b"a".to_vec()))
        );

        stop.stop_within(HANG_GUARD);
        assert!(
            matches!(
                input.try_recv(),
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected)
            ),
            "the thread that sends is gone"
        );
        typed.write_all(b"b").expect("types a key");
        let mut key = [0_u8; 1];
        next_reader.read_exact(&mut key).expect("reads the key");
        assert_eq!(&key, b"b");
    }

    /// A stop that is made before the thread looks again ends it without a read, whether or not the
    /// terminal has input as well: the key stays where the next reader finds it.
    #[test]
    fn a_stop_is_honoured_before_a_terminal_that_has_input() {
        let (terminal, typed) = rustix::pipe::pipe().expect("a pipe");
        let terminal = std::fs::File::from(terminal);
        let mut next_reader = terminal.try_clone().expect("a duplicate");
        std::fs::File::from(typed)
            .write_all(b"k")
            .expect("types a key");
        let (woken, wake) = rustix::pipe::pipe().expect("a pipe");
        drop(wake);
        let (sender, mut input) = tokio::sync::mpsc::unbounded_channel();

        read_until_woken(terminal, &woken, sender);

        assert!(
            matches!(
                input.try_recv(),
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected)
            ),
            "nothing was read, and the thread ended"
        );
        let mut key = [0_u8; 1];
        next_reader.read_exact(&mut key).expect("reads the key");
        assert_eq!(&key, b"k");
    }

    /// Ends the read a thread is blocked in when it is dropped, on every path out of a case, so that
    /// a case that fails does not leave the thread behind.
    struct Release(std::fs::File);

    impl Drop for Release {
        fn drop(&mut self) {
            let _ = self.0.write_all(b"x");
        }
    }

    /// A stop does not wait for good for a thread that does not end, such as one inside a read of a
    /// terminal whose input another process took after the wait said it was there: the end of the
    /// attachment is not held for it. The stop runs on a thread of its own and the case waits for it
    /// against a bound, so that a stop that waits for good fails the case instead of hanging it.
    #[test]
    fn a_stop_gives_up_on_a_thread_that_does_not_end() {
        let (blocked_on, release) = rustix::pipe::pipe().expect("a pipe");
        let _release = Release(std::fs::File::from(release));
        let thread = std::thread::spawn(move || {
            let _ = std::fs::File::from(blocked_on).read(&mut [0_u8; 1]);
        });
        let (_wake_here, wake) = rustix::pipe::pipe().expect("a pipe");
        // The thread's sender is not dropped while the case runs, as a thread inside a read does not.
        let (_inside_a_read, ended) = std::sync::mpsc::channel::<()>();
        let stop = InputStop {
            wake,
            ended,
            thread,
        };

        let (done, returned) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = stop.stop_within(std::time::Duration::from_millis(50));
            let _ = done.send(());
        });

        assert!(
            returned
                .recv_timeout(std::time::Duration::from_secs(20))
                .is_ok(),
            "the stop was still waiting for a thread that does not end"
        );
    }

    /// The variable that makes this test binary, started in a terminal of its own, run the terminal
    /// half of the case below: `tty` reads an open of `/dev/tty`, which is what a command started
    /// with its input redirected from `/dev/tty` reads, and `stdin` reads the terminal that is its
    /// standard input.
    const STOP_PROBE: &str = "KR_ATTACH_STOP_PROBE";

    /// The variable that names the file the case creates once it has typed the key after a stop,
    /// which the terminal half waits for before it reads: the key must be in the terminal's queue
    /// before the next reader looks, so that a reader left waiting is the only one that could take
    /// it.
    const STOP_PROBE_TYPED: &str = "KR_ATTACH_STOP_PROBE_TYPED";

    /// The name the terminal half is run by.
    const STOP_PROBE_CASE: &str =
        "attach::unix_stop::a_key_typed_after_the_stop_reaches_the_next_reader";

    /// How many readers the terminal half starts and stops one after another. A thread that has
    /// just handed on a key is not yet waiting for the next, and a stop that finds it there ends it
    /// before it can take anything, so one round catches a reader that sits in a read only when it
    /// happens to be there first; ten do not miss it.
    const ROUNDS: u32 = 10;

    /// A key typed after the reader was stopped is the next reader's, and not the stopped one's.
    ///
    /// The command goes on to read the terminal itself when an attachment ends in a failure (a window
    /// held open to be read), and the first key pressed is the one it waits for. A reader still
    /// waiting for a key would take it, and the person would press it again. The case runs the
    /// reader in a terminal of its own, over each way the command gets its terminal, has it read one
    /// key to show it is reading, stops it, and then types a key. The next reader must get that key.
    /// On macOS an open of `/dev/tty` is the way a reader of a poll is left blocked.
    #[test]
    fn a_key_typed_after_the_stop_reaches_the_next_reader() {
        use portable_pty::{CommandBuilder, PtySize, native_pty_system};

        if let Some(device) = std::env::var_os(STOP_PROBE) {
            stop_probe_in_a_terminal(device == "tty");
            return;
        }
        for device in ["tty", "stdin"] {
            let pty = native_pty_system()
                .openpty(PtySize {
                    rows: 24,
                    cols: 100,
                    pixel_width: 0,
                    pixel_height: 0,
                })
                .expect("opens a terminal");
            let mut command = CommandBuilder::new(std::env::current_exe().expect("this binary"));
            command.args([
                "--exact",
                STOP_PROBE_CASE,
                "--nocapture",
                "--test-threads=1",
            ]);
            command.env(STOP_PROBE, device);
            let typed = std::env::temp_dir().join(format!(
                "kr-attach-stop-probe-{}-{device}",
                std::process::id()
            ));
            let _ = std::fs::remove_file(&typed);
            command.env(STOP_PROBE_TYPED, &typed);
            let mut child = pty.slave.spawn_command(command).expect("starts the probe");
            drop(pty.slave);
            let mut keys = pty.master.take_writer().expect("a writer");
            let mut output = pty.master.try_clone_reader().expect("a reader");
            let (lines, marks) = std::sync::mpsc::channel::<String>();
            let shown = std::thread::spawn(move || {
                let mut text = String::new();
                let mut line = String::new();
                let mut buffer = [0_u8; 4096];
                while let Ok(read) = output.read(&mut buffer) {
                    if read == 0 {
                        break;
                    }
                    let chunk = String::from_utf8_lossy(&buffer[..read]).into_owned();
                    text.push_str(&chunk);
                    for character in chunk.chars() {
                        if character == '\n' {
                            let _ = lines.send(std::mem::take(&mut line));
                        } else if character != '\r' {
                            line.push(character);
                        }
                    }
                }
                text
            });
            // The probe says when it wants a key: one to read before each stop, one after it.
            let deadline = std::time::Instant::now() + HANG_GUARD;
            loop {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                match marks.recv_timeout(left) {
                    Ok(line) if line.contains("kr-probe:ready") => {
                        keys.write_all(b"a").expect("types a key");
                    }
                    Ok(line) if line.contains("kr-probe:stopped") => {
                        keys.write_all(b"x").expect("types a key");
                        std::fs::write(&typed, b"").expect("says the key is typed");
                    }
                    Ok(line)
                        if line.contains("kr-probe:done") || line.contains("kr-probe:lost") =>
                    {
                        break;
                    }
                    Ok(_) => {}
                    Err(_) => {
                        let _ = child.kill();
                        break;
                    }
                }
            }
            let _ = child.wait();
            drop(keys);
            drop(pty.master);
            let _ = std::fs::remove_file(&typed);
            let shown = shown.join().expect("the probe's output");
            assert!(
                shown.contains("kr-probe:done") && !shown.contains("kr-probe:lost"),
                "reading {device}, a key typed after a stop did not reach the next reader: {shown:?}"
            );
        }
    }

    /// The terminal half of the case above: starts a reader, shows it reads, stops it, and reads the
    /// key typed after, round after round.
    fn stop_probe_in_a_terminal(over_dev_tty: bool) {
        use crate::terminal::{ControllingTerminal, ScreenModes};

        let terminal = if over_dev_tty {
            std::fs::File::options()
                .read(true)
                .write(true)
                .open("/dev/tty")
                .expect("this process has a terminal")
        } else {
            ControllingTerminal::open()
                .expect("standard input is a terminal")
                .handle()
                .try_clone()
                .expect("a duplicate")
        };
        let controlling = ControllingTerminal::over(terminal.try_clone().expect("a duplicate"));
        let saved = controlling.enter_raw_mode().expect("raw mode");
        let switch = super::InputSwitch::new(|| Ok(()), || Ok(()), || Ok(()));
        let typed = std::path::PathBuf::from(
            std::env::var_os(STOP_PROBE_TYPED).expect("the case names the file"),
        );
        for round in 0..ROUNDS {
            let reader = terminal.try_clone().expect("a duplicate");
            let (mut input, stop) = super::spawn_input_reader(reader, &switch).expect("a reader");
            println!("kr-probe:ready:{round}");
            println!("kr-probe:read:{round}:{}", next_read(&mut input).is_some());
            let _ = stop.stop();
            println!("kr-probe:stopped:{round}");
            // Waits for the key to be typed, and to be in the terminal's queue, before it reads.
            let deadline = std::time::Instant::now() + HANG_GUARD;
            while !typed.exists() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            let _ = std::fs::remove_file(&typed);
            let mut next = terminal.try_clone().expect("a duplicate");
            let (sender, receiver) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let mut buffer = [0_u8; 16];
                let read = next.read(&mut buffer).unwrap_or(0);
                let _ = sender.send(buffer[..read].to_vec());
            });
            let got = receiver.recv_timeout(std::time::Duration::from_secs(10));
            if !got.is_ok_and(|bytes| bytes == b"x") {
                println!("kr-probe:lost:{round}");
                let _ = controlling.restore(&saved, None, &ScreenModes::UNASKED);
                return;
            }
        }
        println!("kr-probe:done");
        let _ = controlling.restore(&saved, None, &ScreenModes::UNASKED);
    }
}

/// The first subscription of an attachment.
#[cfg(test)]
mod the_first_subscription {
    use std::collections::VecDeque;

    use kr_client::retry::RETRY_BACKOFF_MIN;
    use kr_protocol::envelope::{ActionTarget, ControlFrame, ParamsValue};
    use kr_protocol::error::{ErrorCode, ProtocolError};
    use kr_protocol::ids::{ActionId, ActionWindowId, AttachmentId, SessionId};
    use kr_protocol::local::LocalBuild;
    use kr_protocol::method::Method;
    use kr_protocol::scalars::Uuid;

    use super::subscribe;
    use crate::bridge::link::{Answer, Link};
    use crate::error::{CliError, Result};

    /// A connection that answers each request with the next answer it was given, and counts them.
    struct Answers {
        answers: VecDeque<Answer>,
        asked: usize,
    }

    impl Answers {
        fn with(answers: impl IntoIterator<Item = Answer>) -> Self {
            Self {
                answers: answers.into_iter().collect(),
                asked: 0,
            }
        }
    }

    impl Link for Answers {
        fn build(&self) -> Option<&LocalBuild> {
            None
        }

        fn action_window_id(&self) -> ActionWindowId {
            ActionWindowId::new("case").expect("a window")
        }

        async fn request<T: serde::Serialize + ?Sized>(
            &mut self,
            _method: Method,
            _params: &T,
        ) -> Result<Answer> {
            self.asked += 1;
            Ok(self.answers.pop_front().expect("an answer for each asking"))
        }

        async fn mutate<T: serde::Serialize + ?Sized>(
            &mut self,
            _method: Method,
            _action_id: ActionId,
            _target: ActionTarget,
            _params: &T,
        ) -> Result<Answer> {
            unreachable!("a subscription is a read")
        }

        async fn recv(&mut self) -> Result<ControlFrame> {
            std::future::pending().await
        }

        async fn send(&mut self, _frame: ControlFrame) -> Result<()> {
            Ok(())
        }

        async fn finish(self) {}
    }

    fn refusing(code: ErrorCode) -> Answer {
        Err(ProtocolError::new(code, "refused"))
    }

    async fn subscribed(link: &mut Answers) -> Result<()> {
        subscribe(
            link,
            SessionId::new(Uuid::from_bytes([1; 16])),
            AttachmentId::new(Uuid::from_bytes([2; 16])),
            Some(7),
        )
        .await
    }

    /// KR-REQ-07.47: a first subscription the session refuses for now changed nothing and is a
    /// read, so it is asked for again after the shared policy's pause and for as many times as the
    /// policy gives, as the subscription that replaces another is. The session's definite word,
    /// and an answer that cannot say what became of the request, end the attachment at the first
    /// asking, with no pause.
    #[tokio::test(start_paused = true)]
    async fn a_subscription_the_session_refuses_for_now_is_asked_for_again_after_the_policys_pause()
    {
        let started = tokio::time::Instant::now();
        let mut link = Answers::with([
            refusing(ErrorCode::ResourceUnavailable),
            refusing(ErrorCode::ResourceUnavailable),
            Ok(ParamsValue::empty()),
        ]);
        subscribed(&mut link)
            .await
            .expect("taken at the third asking");
        assert_eq!(link.asked, 3);
        assert!(
            started.elapsed() >= RETRY_BACKOFF_MIN * 2,
            "a pause before each asking after the first, on the paused clock"
        );

        // Refused for now at every asking: three askings after the first, and the refusal of the
        // fourth is the attachment's end.
        let mut link = Answers::with(std::iter::repeat_n(
            refusing(ErrorCode::ResourceUnavailable),
            4,
        ));
        let Err(CliError::Refused(refused)) = subscribed(&mut link).await else {
            panic!("the refusal ends the attachment");
        };
        assert_eq!(refused.code, ErrorCode::ResourceUnavailable);
        assert_eq!(link.asked, 4);

        // The controls.
        for code in [ErrorCode::PermissionDenied, ErrorCode::OutcomeUnknown] {
            let started = tokio::time::Instant::now();
            let mut link = Answers::with([refusing(code)]);
            let Err(CliError::Refused(refused)) = subscribed(&mut link).await else {
                panic!("{code:?} ends the attachment");
            };
            assert_eq!(refused.code, code);
            assert_eq!(link.asked, 1, "{code:?} is not asked again");
            assert_eq!(started.elapsed(), tokio::time::Duration::ZERO, "{code:?}");
        }
    }
}
