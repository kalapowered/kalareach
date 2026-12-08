//! `kr agent hook`: the call an agent makes into a session.
//!
//! An agent runs this command from a hook, once for each event it reports. The command reads the
//! event from its standard input, tells the worker of the session it runs in one small fact (this
//! agent works, waits, or has ended a turn), prints an empty object and ends with status 0. It
//! carries no decision: the empty object is what an agent reads as no opinion, so the command never
//! allows, denies or holds a tool call, and a hook that fails for any reason leaves the agent as it
//! was.
//!
//! What it sends is a hint. The request names the agent, one state and two digests: `source` stands
//! for the agent's own conversation, and `key` tells one wait of that conversation from another.
//! Nothing the agent wrote travels in it, and nothing is kept: the command writes no file, logs no
//! input and starts no process.
//!
//! On the plain line, the program's path, then `agent`, `hook` and the hook's own options, which is
//! the one form that the host's installer writes, the command ends at [`DEADLINE`], counted from
//! its first line, and at the latest [`WRITER_GRACE`] after it, whatever is slow: the release hold,
//! the input, the lookup of the worker, the connection and the call. Nothing that blocks, a read, a
//! lock or a write, can hold the end: each of the two threads that can write the answer has the
//! other behind it. On that line the command ends with status 0 and an empty error stream, and it
//! writes the one answer, [`NEUTRAL`], at most once, when it misses the deadline, fails or panics as
//! well as when it succeeds. Three ways end with status 0 and no answer: the thread that took the
//! answer is held past the grace; the output has no room at the moment of the poll (a pipe that is
//! full then, also one that a slow reader would have drained a moment later); and an output that
//! the system cannot ask about (the null device on macOS, where nothing is written because nobody
//! reads). A system that is not a Unix one cannot ask whether a write will block: its thread of the
//! deadline writes nothing and ends the process at the deadline, so a writer that is late there
//! still gives status 0 and no answer, and the installer writes no hook element there.
//!
//! A line that reaches the parser first, with a word before `agent` such as `--json`, has no such
//! contract. It can wait at the release hold, admit a package manager's copy and hand over to it,
//! end with status 2 on a bad agent name, which one agent reads as an answer that blocks, and lose
//! the answer at a full output.
//!
//! Without a `KR_SESSION` that parses, the command opens nothing, reads nothing and connects to
//! nothing: it ends at once with the one answer. With one, it holds its release, reads the event and
//! finds the worker from the descriptor that the session published. The command never searches for
//! a session, and it never shows the notice of a newer release: it ends the process itself, before
//! `kr` reaches that notice.

use std::collections::BTreeMap;
use std::io::Read as _;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use clap::ValueEnum as _;
use kr_ipc::install::Running;
use kr_ipc::paths::{EnvironmentPaths, HostPaths};
use kr_protocol::ids::{BuildId, EnvironmentId, SessionId};
use kr_protocol::method::Method;
use kr_protocol::scalars::{Digest256, Nullable};
use kr_protocol::signal::{
    AgentSignalSetParams, AgentSignalSetResult, AgentSignalState, SignalAgent,
};
use kr_protocol::worker::WorkerDescriptor;
use serde::Deserialize;
use sha2::{Digest as _, Sha256};

use crate::bind::{self, Bound};
use crate::cli::{AgentHookArguments, HookAgent};
use crate::error::{CliError, Result};
use crate::report::Completion;
use kr_client::shown::Shown;

/// The most bytes of an agent's input that the command reads. An input over it sends nothing.
pub const INPUT_LIMIT: u64 = 4 * 1024 * 1024;

/// How long the command waits for the agent's input to arrive whole, within [`DEADLINE`].
pub const INPUT_BOUND: Duration = Duration::from_millis(400);

/// How long the whole command may take, counted from its first line.
pub const DEADLINE: Duration = Duration::from_millis(500);

/// The most environment directories the command looks into for the session's descriptor.
const ENVIRONMENTS_LOOKED_INTO: usize = 64;

/// How the command ends. It is the same in every case. It has no `Debug`: its text is bytes that the
/// command writes, and nothing prints them as a debugging aid.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Ending {
    /// The process's exit status.
    pub status: u8,
    /// What the command writes to its standard output, and nothing else anywhere.
    pub text: &'static [u8],
}

/// The ending of every run: an empty object that an agent reads as no opinion, and status 0.
pub const NEUTRAL: Ending = Ending {
    status: 0,
    text: b"{}\n",
};

/// What one event of an agent does to the host's record of that agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    /// The event is known and tells the host nothing it needs.
    Nothing,
    /// The agent works.
    Working,
    /// The agent waits, and the key names the wait.
    Blocked(Wait),
    /// The wait that the key names ended.
    Cleared(Wait),
    /// The turn ended.
    Done,
    /// The turn or the conversation ended with nothing to review.
    Idle,
}

/// What a key is made from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    /// A tool call: its name and its input.
    Call,
    /// An elicitation: the name of the server that asks.
    Elicitation,
}

/// One event of one agent, and what it does.
#[derive(Clone, Copy, Debug)]
pub struct Event {
    /// The agent that reports it.
    pub agent: SignalAgent,
    /// The agent's name for the event.
    pub name: &'static str,
    /// What the event does.
    pub effect: Effect,
}

impl Event {
    /// A row that an event of this name selects.
    const fn of(agent: SignalAgent, name: &'static str, effect: Effect) -> Self {
        Self {
            agent,
            name,
            effect,
        }
    }
}

/// The one table of events. An event that no row names changes nothing.
///
/// A permission REQUEST sets a wait, and a notice of any kind sets none: a notice arrives after a
/// pause, the request at once, and a signal that clears waits cannot depend on a notice that may
/// not come. An agent's own names are the vendor's: a name that the vendor changes is a row to
/// change here and nowhere else.
pub const EVENTS: &[Event] = &[
    // Claude Code.
    Event::of(
        SignalAgent::ClaudeCode,
        "PermissionRequest",
        Effect::Blocked(Wait::Call),
    ),
    Event::of(
        SignalAgent::ClaudeCode,
        "PermissionDenied",
        Effect::Cleared(Wait::Call),
    ),
    Event::of(
        SignalAgent::ClaudeCode,
        "PostToolUse",
        Effect::Cleared(Wait::Call),
    ),
    Event::of(
        SignalAgent::ClaudeCode,
        "PostToolUseFailure",
        Effect::Cleared(Wait::Call),
    ),
    Event::of(
        SignalAgent::ClaudeCode,
        "Elicitation",
        Effect::Blocked(Wait::Elicitation),
    ),
    Event::of(
        SignalAgent::ClaudeCode,
        "ElicitationResult",
        Effect::Cleared(Wait::Elicitation),
    ),
    Event::of(SignalAgent::ClaudeCode, "UserPromptSubmit", Effect::Working),
    Event::of(SignalAgent::ClaudeCode, "Stop", Effect::Done),
    Event::of(SignalAgent::ClaudeCode, "StopFailure", Effect::Idle),
    Event::of(SignalAgent::ClaudeCode, "Interrupt", Effect::Idle),
    Event::of(SignalAgent::ClaudeCode, "SessionEnd", Effect::Idle),
    Event::of(SignalAgent::ClaudeCode, "Notification", Effect::Nothing),
    // Codex: the events whose meaning is the same.
    Event::of(
        SignalAgent::Codex,
        "PermissionRequest",
        Effect::Blocked(Wait::Call),
    ),
    Event::of(
        SignalAgent::Codex,
        "PostToolUse",
        Effect::Cleared(Wait::Call),
    ),
    Event::of(SignalAgent::Codex, "UserPromptSubmit", Effect::Working),
    Event::of(SignalAgent::Codex, "Stop", Effect::Done),
    Event::of(SignalAgent::Codex, "Interrupt", Effect::Idle),
    Event::of(SignalAgent::Codex, "SessionEnd", Effect::Idle),
];

/// The members of an agent's input that the command reads. Every other member is ignored, and a
/// member of another type than the one expected reads as absent.
#[derive(Default, Deserialize)]
struct Input {
    #[serde(default, deserialize_with = "text")]
    session_id: Option<String>,
    #[serde(default, deserialize_with = "text")]
    hook_event_name: Option<String>,
    #[serde(default, deserialize_with = "text")]
    tool_name: Option<String>,
    #[serde(default)]
    tool_input: Option<Json>,
    #[serde(default, deserialize_with = "text")]
    mcp_server_name: Option<String>,
}

/// Reads a member that is text, and takes anything else, and an empty text, as absent.
fn text<'de, D>(deserializer: D) -> std::result::Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Member {
        Text(String),
        Other(serde::de::IgnoredAny),
    }
    Ok(match Member::deserialize(deserializer)? {
        Member::Text(text) if !text.is_empty() => Some(text),
        Member::Text(_) | Member::Other(_) => None,
    })
}

/// Takes the process over for `kr agent hook`, from the first line of `kr`'s own entry, and ends it
/// with [`NEUTRAL`]. The agent's name is read from the command line by hand: no parser stands
/// between the process's start and the deadline. A line that asks for help does not come here: it
/// is a person's question, and the parser answers it.
pub fn enter() -> ! {
    take_over(Entry::Early)
}

/// How the command was reached.
#[derive(Clone, Copy)]
pub enum Entry {
    /// From the first line of `kr`'s own entry: nothing has run yet, and the agent's name is on the
    /// command line.
    Early,
    /// From the parser, for the agent that it read: `kr` has started the security library before it
    /// runs a parsed command.
    Parsed(HookAgent),
}

impl Entry {
    /// Whether the command starts the security library itself. A line that reached the parser
    /// found the library started already, and a second start is a second entry into it, which the
    /// library's own order check refuses in a test build and which a release build answers with
    /// the same result, so the command asks once.
    #[must_use]
    pub const fn starts_the_library(self) -> bool {
        matches!(self, Self::Early)
    }
}

/// Runs `kr agent hook` for a command line that the parser read. It never returns a result: it ends
/// the process as [`enter`] does.
///
/// # Errors
///
/// Never fails: the result type is the command table's.
pub async fn run(
    _paths: &HostPaths,
    arguments: &AgentHookArguments,
    _json: bool,
) -> Result<Completion> {
    take_over(Entry::Parsed(arguments.agent))
}

/// The part of [`DEADLINE`] that the answer is given: the answer starts to be written this long
/// before the thread of the deadline ends the process.
const WRITE_ROOM: Duration = Duration::from_millis(20);

/// How long after the deadline the thread that did not take the answer waits for the one that did,
/// before it ends the process itself. The taker ends the process once its write is made, which takes
/// no time where the output has room, so the wait runs out only when the taker is held: between its
/// take and its write, or in a write that waits (another writer took the room after the poll, a
/// file on storage that waits). The command then ends with status 0 and no answer, this long after
/// the deadline: the latest end of the command on every path. It is counted from the one deadline,
/// by both threads.
pub const WRITER_GRACE: Duration = Duration::from_millis(100);

/// How long a build with the `testing` feature holds a thread that a case asks it to hold: far over
/// the deadline and the grace, so that a thread that is held cannot be the one that ends the
/// command.
#[cfg(feature = "testing")]
const SEAM_HOLD: Duration = Duration::from_millis(2_000);

/// Whether the answer has been taken, by the writer or by the thread of the deadline. Whoever takes
/// it writes it, so it is written once.
static ANSWER_TAKEN: AtomicBool = AtomicBool::new(false);

/// Takes the right to write the answer, and says whether it is the caller's: the first caller has
/// it, and every later one does not.
fn take_the_answer() -> bool {
    !ANSWER_TAKEN.swap(true, Ordering::SeqCst)
}

/// The variable that makes a build with the `testing` feature fail the start of the thread of the
/// deadline, so that a case can show that the command then writes nothing. No other build reads it.
#[cfg(feature = "testing")]
const NO_WATCHDOG_VARIABLE: &str = "KR_TEST_HOOK_NO_WATCHDOG";

/// The variable that makes a build with the `testing` feature panic at the start of the work, so
/// that a case can show what the agent gets from a panic. No other build reads it.
#[cfg(feature = "testing")]
const PANIC_VARIABLE: &str = "KR_TEST_HOOK_PANIC";

/// The variable that makes a build with the `testing` feature hold the thread that writes the answer
/// before it does anything, until the thread of the deadline has taken the answer or [`SEAM_HOLD`]
/// has passed, so that a case can show what the command gives when that thread is late. No other
/// build reads it.
#[cfg(feature = "testing")]
const HOLD_WRITER_VARIABLE: &str = "KR_TEST_HOOK_HOLD_WRITER";

/// The variable that makes a build with the `testing` feature hold one thread for [`SEAM_HOLD`]
/// after it took the answer and before it writes it: its value is `writer` or `deadline`, the name
/// of the thread. A case then shows that the other thread ends the command. No other build reads it.
#[cfg(feature = "testing")]
const HOLD_AFTER_TAKE_VARIABLE: &str = "KR_TEST_HOOK_HOLD_AFTER_TAKE";

/// The variable that makes a build with the `testing` feature fail the start of the thread that
/// writes the answer, so that a case can show that the command then writes nothing. No other build
/// reads it.
#[cfg(feature = "testing")]
const NO_WRITER_VARIABLE: &str = "KR_TEST_HOOK_NO_WRITER";

/// Holds the thread called `thread` for [`SEAM_HOLD`], when a case asks for that thread to be held
/// after its take.
#[cfg(feature = "testing")]
fn hold_after_the_take(thread: &str) {
    if std::env::var(HOLD_AFTER_TAKE_VARIABLE).is_ok_and(|named| named == thread) {
        std::thread::sleep(SEAM_HOLD);
    }
}

/// Holds the thread that writes the answer, when a case asks for that, until the thread of the
/// deadline has taken the answer or [`SEAM_HOLD`] has passed.
#[cfg(feature = "testing")]
fn hold_the_writer() {
    if std::env::var_os(HOLD_WRITER_VARIABLE).is_some() {
        let until = Instant::now() + SEAM_HOLD;
        while !ANSWER_TAKEN.load(Ordering::SeqCst) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

/// Starts the deadline, does the work, and hands the one answer to the thread that writes it.
///
/// Three threads end the command. The writer writes the answer when the work is over, or
/// [`WRITE_ROOM`] before the deadline when the work is not, and then ends the process. The thread of
/// the deadline ends the process at the deadline. Each of the two takes the right to write the
/// answer first, and the one that takes it writes it, so the answer is written at most once. The
/// thread that does not take it waits until [`WRITER_GRACE`] after the deadline, counted from the
/// one deadline, and then ends the process with status 0: so each write has the other thread behind
/// it, and the command ends at the deadline plus the grace at the latest on every path. At the
/// deadline the thread of the deadline writes the answer itself when the writer has not taken it, so
/// a writer that is late loses nothing; a writer that took it and is held past the grace loses it.
/// A write is made on a Unix system only where the output has room at the moment of a poll. A system
/// that is not a Unix one cannot ask: there the thread of the deadline writes nothing and ends the
/// process at the deadline. The thread of the deadline is started after the writer and only if the
/// writer started, so it writes only with a writer behind its write. The work has a thread of its
/// own, which no runtime drives: a line that reaches the parser comes here from inside the
/// command's runtime, and a runtime cannot be started on a thread that drives one. The caller's
/// thread waits for the end that the others bring. When the writer or the thread of the deadline
/// cannot be started, nothing bounds a write: the command writes nothing and ends at once with
/// status 0.
fn take_over(entry: Entry) -> ! {
    let deadline = Instant::now() + DEADLINE;
    let (hand_over, answer) = mpsc::channel::<Ending>();
    if !(start_writer(deadline, answer) && start_watchdog(deadline)) {
        // No writer, or no thread of the deadline: nothing would bound a write, and an output that
        // nobody reads would hold the agent. The command ends at once with status 0 and an empty
        // output, which both agents read as no opinion.
        std::process::exit(i32::from(NEUTRAL.status));
    }
    // A panic says nothing anywhere: the one answer is all that the agent gets.
    std::panic::set_hook(Box::new(|_| {}));
    if !start_work(entry, deadline, hand_over.clone()) {
        let _ = hand_over.send(NEUTRAL);
    }
    loop {
        std::thread::park();
    }
}

/// Starts the thread that does the work, and says whether it started. The thread hands the ending
/// of the work to the writer. Its stack is the size of a main thread's on the systems that `kr`
/// runs on, so the work has the room it would have there.
fn start_work(entry: Entry, deadline: Instant, hand_over: mpsc::Sender<Ending>) -> bool {
    std::thread::Builder::new()
        .name("hook-work".to_owned())
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            let _ = hand_over.send(ending_after(|| work(entry, deadline)));
        })
        .is_ok()
}

/// Runs `body` and gives the ending of the command, whether `body` returns or panics.
pub fn ending_after(body: impl FnOnce()) -> Ending {
    let _ = std::panic::catch_unwind(AssertUnwindSafe(body));
    NEUTRAL
}

/// Starts the thread that ends the process at `deadline`, and says whether it started.
///
/// The thread takes no lock: it sleeps until the deadline, and then it ends the process with
/// `exit`, whatever the other threads are doing. A thread that is blocked in a read or a lock ends
/// with the process. On a Unix system it first takes the answer and writes it where the writer has
/// not (see [`end_at_the_deadline`]); where the writer took it, it waits for the end of the grace
/// and ends the process, so a write of the writer that waits holds the command no longer than the
/// grace. `exit` runs the standard library's clean-up of the standard output, which only tries its
/// lock and flushes a buffer that is empty, because the command never writes through the library's
/// standard output. It is started after the writer, and only when the writer started.
fn start_watchdog(deadline: Instant) -> bool {
    // A build with the `testing` feature fails this start when a case asks for it.
    #[cfg(feature = "testing")]
    if std::env::var_os(NO_WATCHDOG_VARIABLE).is_some() {
        return false;
    }
    std::thread::Builder::new()
        .name("hook-deadline".to_owned())
        .spawn(move || {
            std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
            end_at_the_deadline(deadline);
        })
        .is_ok()
}

/// Waits until [`WRITER_GRACE`] after `deadline`, counted from the deadline and not from when the
/// calling thread runs. The thread that lost the take waits so, for the thread that took it.
fn wait_out_the_grace(deadline: Instant) {
    std::thread::sleep((deadline + WRITER_GRACE).saturating_duration_since(Instant::now()));
}

/// Ends the process at the deadline. When the writer has not taken the answer, the thread of the
/// deadline takes it and writes it, so an answer that the writer was too late for is not lost, and
/// the writer, behind this write, ends the process at the end of the grace if the write waits. When
/// the writer has taken the answer, this thread waits until the end of the grace for the writer to
/// end the process, and then ends it with no answer.
#[cfg(unix)]
fn end_at_the_deadline(deadline: Instant) -> ! {
    if take_the_answer() {
        #[cfg(feature = "testing")]
        hold_after_the_take("deadline");
        crate::output::write_through_a_copy(NEUTRAL.text);
    } else {
        wait_out_the_grace(deadline);
    }
    std::process::exit(i32::from(NEUTRAL.status));
}

/// Ends the process at the deadline and writes nothing: a system that is not a Unix one cannot ask
/// whether a write will block, and a write that blocks must not hold the end. A writer that is late
/// there gives no answer, and the command still ends with status 0.
#[cfg(not(unix))]
fn end_at_the_deadline(_deadline: Instant) -> ! {
    std::process::exit(i32::from(NEUTRAL.status));
}

/// Starts the thread that writes the answer, and says whether it started.
///
/// The thread writes the ending that `answer` brings, or [`NEUTRAL`] [`WRITE_ROOM`] before
/// `deadline` when none has come, and ends the process with the ending's status. When the thread of
/// the deadline took the answer first, this thread waits until the end of the grace and ends the
/// process with status 0 and no answer of its own, so that the write of the thread of the deadline
/// has a bound. A write that fails or that the output has no room for is no error: an agent that
/// closed its end of the output, or that reads nothing from a full one, gets no answer, and the
/// command still ends with status 0.
fn start_writer(deadline: Instant, answer: mpsc::Receiver<Ending>) -> bool {
    // A build with the `testing` feature fails this start when a case asks for it.
    #[cfg(feature = "testing")]
    if std::env::var_os(NO_WRITER_VARIABLE).is_some() {
        return false;
    }
    std::thread::Builder::new()
        .name("hook-answer".to_owned())
        .spawn(move || {
            // A build with the `testing` feature holds this thread when a case asks for it.
            #[cfg(feature = "testing")]
            hold_the_writer();
            let wait = deadline
                .saturating_duration_since(Instant::now())
                .saturating_sub(WRITE_ROOM);
            let ending = answer.recv_timeout(wait).unwrap_or(NEUTRAL);
            if !take_the_answer() {
                wait_out_the_grace(deadline);
                std::process::exit(i32::from(NEUTRAL.status));
            }
            #[cfg(feature = "testing")]
            hold_after_the_take("writer");
            crate::output::write_through_a_copy(ending.text);
            std::process::exit(i32::from(ending.status));
        })
        .is_ok()
}

/// The agent that a name on the command line stands for: `agent hook <name>`, as the operating
/// system gave the arguments.
fn named_on_the_command_line() -> Option<HookAgent> {
    let mut arguments = std::env::args_os().skip(1);
    let (group, command, name) = (arguments.next()?, arguments.next()?, arguments.next()?);
    if group != "agent" || command != "hook" {
        return None;
    }
    HookAgent::from_str(name.to_str()?, false).ok()
}

/// What the command does, in order, ending at the first step that has nothing to do. Every step that
/// fails ends the work and nothing else: the answer is the caller's.
fn work(entry: Entry, deadline: Instant) {
    // A build with the `testing` feature panics here when a case asks for it.
    #[cfg(feature = "testing")]
    assert!(
        std::env::var_os(PANIC_VARIABLE).is_none(),
        "a panic that a case asked for"
    );
    // Outside a session there is nothing to tell and nothing to open: this is what every tool call
    // of an agent pays on a computer where no session is running.
    let Some(session) = crate::resolve::current_session() else {
        return;
    };
    // The release this program belongs to is held for as long as it runs, and never waited for: a
    // release that is being removed or replaced is no place for a hook to start work.
    let Ok(running) = kr_ipc::install::this_process_without_waiting() else {
        return;
    };
    // A copy in a package manager's prefix never sends, admitted or not: its first command is the
    // one that admits it, and this is not that command. A hook's line names the store's own
    // path, which the installer writes. The directory that the release read is the place that
    // decides: nothing reads the place again, so nothing waits.
    #[cfg(unix)]
    if let Running::Loose { directory } = &running
        && directory
            .parent()
            .and_then(crate::update::admit::installer_of)
            .is_some()
    {
        return;
    }
    let named = match entry {
        Entry::Early => named_on_the_command_line(),
        Entry::Parsed(agent) => Some(agent),
    };
    let Some(agent) = named.map(signal_agent) else {
        return;
    };
    // The worker's check needs the security library, which a parsed line found started already.
    if entry.starts_the_library() && kr_crypto::start::start().is_err() {
        return;
    }
    let Some(input) = read_input(deadline) else {
        return;
    };
    let Some(signal) = signal_for(agent, session, &input) else {
        return;
    };
    let Some(build_id) = build_id_of(&running) else {
        return;
    };
    let Ok(paths) = HostPaths::discover() else {
        return;
    };
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return;
    };
    let _ = runtime.block_on(deliver(&paths, &signal, build_id));
}

/// The build identifier that this program presents, from the release it holds.
fn build_id_of(running: &Running) -> Option<BuildId> {
    BuildId::new(format!("kr/{}", running.stated_release(crate::RELEASE))).ok()
}

/// The reason that nothing was sent. It is never shown.
fn unsent() -> CliError {
    CliError::Other(Shown::said("the hook sent no signal"))
}

/// The agent that a name on the command line stands for.
const fn signal_agent(agent: HookAgent) -> SignalAgent {
    match agent {
        HookAgent::ClaudeCode => SignalAgent::ClaudeCode,
        HookAgent::Codex => SignalAgent::Codex,
    }
}

/// Reads the agent's input, up to [`INPUT_LIMIT`] bytes, for [`INPUT_BOUND`] and not past
/// `deadline`.
///
/// The read runs on a thread of its own, so an agent that holds its input open leaves the command
/// to go on without it: the thread ends with the process.
fn read_input(deadline: Instant) -> Option<Vec<u8>> {
    let (sender, receiver) = mpsc::channel();
    std::thread::Builder::new()
        .name("hook-input".to_owned())
        .spawn(move || {
            let mut buffer = Vec::new();
            let read = std::io::stdin()
                .lock()
                .take(INPUT_LIMIT + 1)
                .read_to_end(&mut buffer);
            let whole = read.is_ok() && u64::try_from(buffer.len()).is_ok_and(|n| n <= INPUT_LIMIT);
            let _ = sender.send(whole.then_some(buffer));
        })
        .ok()?;
    let wait = INPUT_BOUND.min(deadline.saturating_duration_since(Instant::now()));
    receiver.recv_timeout(wait).ok()?
}

/// Works out the signal that one event of `agent` stands for in the session `session`, or `None`
/// when the input cannot be read, names no conversation, or is an event that changes nothing.
#[must_use]
pub fn signal_for(
    agent: SignalAgent,
    session: SessionId,
    input: &[u8],
) -> Option<AgentSignalSetParams> {
    let input: Input = serde_json::from_slice(input).ok()?;
    let conversation = input.session_id.as_deref()?;
    let name = input.hook_event_name.as_deref()?;
    let event = EVENTS
        .iter()
        .find(|event| event.agent == agent && event.name == name)?;
    let (state, wait) = match event.effect {
        Effect::Nothing => return None,
        Effect::Working => (AgentSignalState::Working, None),
        Effect::Blocked(wait) => (AgentSignalState::Blocked, Some(wait)),
        Effect::Cleared(wait) => (AgentSignalState::Clear, Some(wait)),
        Effect::Done => (AgentSignalState::Done, None),
        Effect::Idle => (AgentSignalState::Idle, None),
    };
    Some(AgentSignalSetParams {
        session_id: session,
        agent,
        state,
        source: source_digest(agent, conversation),
        key: Nullable(wait.map(|wait| key_digest(agent, wait, &input))),
    })
}

/// The digest that stands for the agent's own conversation.
fn source_digest(agent: SignalAgent, conversation: &str) -> Digest256 {
    let mut hasher = Sha256::new();
    put(&mut hasher, b"kr-agent-signal-source/1");
    put(&mut hasher, agent.as_str().as_bytes());
    put(&mut hasher, conversation.as_bytes());
    Digest256::from_bytes(hasher.finalize().into())
}

/// The digest that tells one wait of a conversation from another.
///
/// A tool call is told by its name and its input at the request and at the end, and by nothing
/// else: the request of a permission carries no identity of the call, so no identity can stand in
/// the key. The input stands without its `description` member, which one agent gives at the request
/// and not at the end. An identical parallel call has the same key, and the host counts such waits.
/// An elicitation is told by the name of its server alone, at both events.
fn key_digest(agent: SignalAgent, wait: Wait, input: &Input) -> Digest256 {
    let mut hasher = Sha256::new();
    put(&mut hasher, b"kr-agent-signal-key/1");
    put(&mut hasher, agent.as_str().as_bytes());
    match wait {
        Wait::Call => {
            put(&mut hasher, b"call");
            put(
                &mut hasher,
                input.tool_name.as_deref().unwrap_or_default().as_bytes(),
            );
            absorb_tool_input(
                &mut hasher,
                input.tool_input.as_ref().unwrap_or(&Json::Null),
            );
        }
        Wait::Elicitation => {
            put(&mut hasher, b"elicitation");
            put(
                &mut hasher,
                input
                    .mcp_server_name
                    .as_deref()
                    .unwrap_or_default()
                    .as_bytes(),
            );
        }
    }
    Digest256::from_bytes(hasher.finalize().into())
}

/// The member of a tool's input that a key leaves out: words for the person, which an agent gives
/// at the request of a permission and not always at the end of the call.
const LEFT_OUT_OF_A_KEY: &str = "description";

/// Adds a tool's input to a key: as [`absorb`] adds any value, except that an input that is an
/// object stands without its member [`LEFT_OUT_OF_A_KEY`].
fn absorb_tool_input(hasher: &mut Sha256, input: &Json) {
    let Json::Members(members) = input else {
        absorb(hasher, input);
        return;
    };
    let kept = || {
        members
            .iter()
            .filter(|(name, _)| name.as_str() != LEFT_OUT_OF_A_KEY)
    };
    hasher.update([7]);
    count(hasher, kept().count());
    for (name, member) in kept() {
        put(hasher, name.as_bytes());
        absorb(hasher, member);
    }
}

/// Adds one field to a digest, with its length first, so that two fields never run together.
fn put(hasher: &mut Sha256, bytes: &[u8]) {
    count(hasher, bytes.len());
    hasher.update(bytes);
}

/// A JSON value of an agent's input, read to be digested. The members of an object stand in the
/// order of their names, so the order in which an agent wrote them changes nothing.
#[derive(Deserialize)]
#[serde(untagged)]
enum Json {
    Null,
    Flag(bool),
    Whole(i64),
    Large(u64),
    Real(f64),
    Text(String),
    List(Vec<Json>),
    Members(BTreeMap<String, Json>),
}

/// Adds how many there are of something to a digest.
fn count(hasher: &mut Sha256, number: usize) {
    hasher.update(u64::try_from(number).unwrap_or(u64::MAX).to_be_bytes());
}

/// Adds a JSON value to a digest, each kind of value under a mark of its own.
fn absorb(hasher: &mut Sha256, value: &Json) {
    match value {
        Json::Null => hasher.update([0]),
        Json::Flag(flag) => hasher.update([1, u8::from(*flag)]),
        Json::Whole(number) => {
            hasher.update([2]);
            hasher.update(number.to_be_bytes());
        }
        Json::Large(number) => {
            hasher.update([3]);
            hasher.update(number.to_be_bytes());
        }
        Json::Real(number) => {
            hasher.update([4]);
            hasher.update(number.to_bits().to_be_bytes());
        }
        Json::Text(text) => {
            hasher.update([5]);
            put(hasher, text.as_bytes());
        }
        Json::List(items) => {
            hasher.update([6]);
            count(hasher, items.len());
            for item in items {
                absorb(hasher, item);
            }
        }
        Json::Members(members) => {
            hasher.update([7]);
            count(hasher, members.len());
            for (name, member) in members {
                put(hasher, name.as_bytes());
                absorb(hasher, member);
            }
        }
    }
}

/// Makes the one connection to the session's worker and sends the signal.
async fn deliver(
    paths: &HostPaths,
    signal: &AgentSignalSetParams,
    build_id: BuildId,
) -> Result<()> {
    let descriptor = published(paths, signal.session_id).ok_or_else(unsent)?;
    let bound = Bound { descriptor };
    let mut client = bind::open_for_a_call(&bound, build_id).await?;
    let _: AgentSignalSetResult =
        bind::mutate(&mut client, Method::AgentSignalSet, bound.target(), signal).await?;
    Ok(())
}

/// Reads the descriptor that the session published, from the directories of this installation.
/// It reads and writes nothing else, and it makes no environment that does not exist.
fn published(paths: &HostPaths, session: SessionId) -> Option<WorkerDescriptor> {
    environments(paths).iter().find_map(|environment| {
        kr_ipc::descriptor::read(environment, session)
            .ok()
            .flatten()
    })
}

/// The environments that have a directory in this installation, read and never made. The
/// installation's own identity is read as the host reads it: a file of its owner's, of a fixed
/// size, that never makes a read wait.
fn environments(paths: &HostPaths) -> Vec<EnvironmentPaths> {
    let mut found: Vec<EnvironmentId> = Vec::new();
    if let Ok(Some(own)) = paths.recorded_environment_id() {
        found.push(own);
    }
    if let Ok(entries) = std::fs::read_dir(paths.state_root().join("environments")) {
        for entry in entries.flatten().take(ENVIRONMENTS_LOOKED_INTO) {
            if let Ok(other) = kr_ipc::paths::read_environment_marker(&entry.path())
                && !found.contains(&other)
            {
                found.push(other);
            }
        }
    }
    found
        .into_iter()
        .map(|identifier| paths.environment(identifier))
        .collect()
}
