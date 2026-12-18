//! `kr wait`: a program in one session waits for the end of one command of another session and is
//! told how that command ended.
//!
//! The command reads nothing else of the session: no command line, no directory and no output. It
//! binds once, to the command that runs when it asks or, with none running, to the next one to
//! start, and then asks about that command alone until it ends, the session closes, the answer is
//! lost for good or the time is up. A lost first answer binds nothing new while the worker holds
//! the wait's binding, which it does for the newest 256 waits. What the command ended with is
//! printed and is never the command's own exit code: a script reads the status from `--json`.
//!
//! * **One deadline.** The time starts before the caller's own session or the target is looked for
//!   and covers every stage, each connection and each request. Each connect and each request has a
//!   bound of its own, never more than the time left, and a request that did not answer closes its
//!   connection, which is not used again. The clock counts a computer's sleep, and the deadline is
//!   tested before an answer is taken, so an answer that arrives after a long pause is not taken.
//!   The one limit: the time cannot stop a call that blocks, which are the lookups of the session
//!   and of the environments and the final writes, and while one blocks no signal acts either.
//! * **The caller's environment comes first.** The target is looked for in the caller's own
//!   environment alone, and the registry is asked about the bound session's identifier in that
//!   environment, so a session of another environment is answered as one that does not exist.
//! * **Fixed words.** No failure text names an environment, a session or a command.
//! * **Cost.** One connection, one question a second: about 600 for the default time, and 86,400 a
//!   day for the longest. A question takes the fence's note, the session and the fence's lease
//!   within one budget of 250 ms for the three, and then the session's input domain with no budget.
//!   The questions go to the worker alone, but the registry of the control daemon is read when the
//!   session is looked for and each time a worker does not answer. No attachment is made and no
//!   journal entry is written. A privacy turn-on of the session waits up to five seconds after the
//!   last answer to a wait.

use std::time::Duration;

use kr_client::shown::Shown;
use kr_ipc::client::LocalClient;
use kr_ipc::paths::HostPaths;
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::ids::{BuildId, CommandWaitId, EnvironmentId, SessionId};
use kr_protocol::method::Method;
use kr_protocol::scalars::{Nullable, U64};
use kr_protocol::session_command_result::{
    CommandResultState, SessionCommandResultParams, SessionCommandResultResult,
};
use kr_protocol::worker::WorkerDescriptor;
use kr_transport::clock::{ContinuousClock, ContinuousInstant, SystemContinuousClock};

use crate::bind::{self, Membership};
use crate::error::{CliError, Result};
use crate::output::{self, Document};
use crate::report::Completion;
use crate::resolve::{self, KnownEnvironment, Registered, SessionSelector};

/// How long a wait lasts when no time is given.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// The least time a wait may be given.
pub const LEAST_TIMEOUT: Duration = Duration::from_secs(1);
/// The most time a wait may be given.
pub const MOST_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);

/// How long one connection or one question may take, and never more than the time left.
const STAGE_BOUND: Duration = Duration::from_secs(10);
/// How long the wait rests between two questions.
const POLL_EVERY: Duration = Duration::from_secs(1);

/// Reads the time a person gave: a whole number and one of `s`, `m` or `h`.
///
/// # Errors
///
/// Returns a usage failure when the text is not that, or is outside [`LEAST_TIMEOUT`] and
/// [`MOST_TIMEOUT`].
pub fn parse_timeout(text: &str) -> Result<Duration> {
    let refused = || {
        CliError::Usage(Shown::said(
            "the time is a whole number followed by s, m or h, from 1s to 24h",
        ))
    };
    let Some((at, unit)) = text.char_indices().last() else {
        return Err(refused());
    };
    let digits = &text[..at];
    let factor: u64 = match unit {
        's' => 1,
        'm' => 60,
        'h' => 3_600,
        _ => return Err(refused()),
    };
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(refused());
    }
    let seconds = digits
        .parse::<u64>()
        .ok()
        .and_then(|count| count.checked_mul(factor))
        .ok_or_else(refused)?;
    let time = Duration::from_secs(seconds);
    if time < LEAST_TIMEOUT || time > MOST_TIMEOUT {
        return Err(refused());
    }
    Ok(time)
}

/// What a command's end came to when it ended with a status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ended {
    /// The status the command ended with.
    pub exit_status: u64,
    /// How long it ran, in milliseconds.
    pub duration_ms: u64,
    /// When it started, by the shell's clock, in milliseconds since the epoch.
    pub started_at_ms: u64,
    /// When it ended: the start plus the duration, added by the worker.
    pub ended_at_ms: u64,
}

/// Why a wait ended with no status to give.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoEnd {
    /// The worker cannot say how the command ended and never will: it no longer holds the command,
    /// another command followed it, privacy mode is on, or the caller's history does not reach it.
    NotAvailable,
    /// The session closed.
    Closed,
    /// The session has no shell integration, so no command of it is reported.
    NoShellIntegration,
    /// The time ran out.
    TimedOut,
    /// A signal ended the wait.
    Interrupted,
}

impl NoEnd {
    /// The exit code of a wait that ended this way. An interrupted wait is ended by the signal
    /// itself, so the code 1 given here for it is never used: the documents show none.
    #[must_use]
    pub const fn exit_code(self) -> u8 {
        match self {
            Self::NotAvailable => 12,
            Self::Closed => 13,
            Self::NoShellIntegration => 14,
            Self::TimedOut => 15,
            Self::Interrupted => 1,
        }
    }

    /// The word the `--json` document gives.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::NotAvailable => "not_available",
            Self::Closed => "closed",
            Self::NoShellIntegration => "no_shell_integration",
            Self::TimedOut => "timed_out",
            Self::Interrupted => "interrupted",
        }
    }

    /// The line a person reads.
    #[must_use]
    pub const fn line(self) -> &'static str {
        match self {
            Self::NotAvailable => "not available",
            Self::Closed => "session closed",
            Self::NoShellIntegration => "no shell integration in that session",
            Self::TimedOut => "time ran out",
            Self::Interrupted => "interrupted",
        }
    }
}

/// How a wait came out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The command ended.
    Ended(Ended),
    /// It ended with no status to give.
    NoEnd(NoEnd),
}

impl Outcome {
    /// The document `--json` prints: five members, always, of which the last four are null unless
    /// the command ended. No command, directory, serial, identifier or name is among them.
    #[must_use]
    pub fn document(self) -> Document {
        let (word, held) = match self {
            Self::Ended(ended) => ("ended", Some(ended)),
            Self::NoEnd(why) => (why.word(), None),
        };
        Document::new()
            .with("outcome", word)
            .with("exit_status", held.map(|ended| ended.exit_status))
            .with("duration_ms", held.map(|ended| ended.duration_ms))
            .with("started_at_ms", held.map(|ended| ended.started_at_ms))
            .with("ended_at_ms", held.map(|ended| ended.ended_at_ms))
    }

    /// The line a person reads.
    #[must_use]
    pub fn line(self) -> Shown {
        match self {
            Self::Ended(ended) => ended.line(),
            Self::NoEnd(why) => Shown::said(why.line()),
        }
    }
}

impl Ended {
    fn line(self) -> Shown {
        kr_client::shown!(
            "ended with status {} after {}.{} s",
            self.exit_status,
            self.duration_ms / 1_000,
            (self.duration_ms % 1_000) / 100
        )
    }
}

/// The one deadline of a wait, on the clock that counts a computer's sleep.
pub(crate) struct Deadline<'a> {
    clock: &'a dyn ContinuousClock,
    end: ContinuousInstant,
}

impl<'a> Deadline<'a> {
    /// Starts the time now.
    pub(crate) fn start(clock: &'a dyn ContinuousClock, time: Duration) -> Self {
        let now = clock.now();
        Self {
            clock,
            end: now.checked_add(time).unwrap_or(now),
        }
    }

    /// How much of the time is left.
    pub(crate) fn left(&self) -> Duration {
        self.end.saturating_duration_since(self.clock.now())
    }

    /// Whether the time is up.
    pub(crate) fn passed(&self) -> bool {
        self.clock.now() >= self.end
    }

    /// The most one stage may take: its own bound, and never more than the time left.
    pub(crate) fn bound(&self, stage: Duration) -> Duration {
        stage.min(self.left())
    }
}

/// How fast a wait goes.
#[derive(Clone, Copy)]
pub(crate) struct Pace {
    /// The bound of one connection or one question.
    pub(crate) stage: Duration,
    /// The rest between two questions.
    pub(crate) poll: Duration,
}

impl Pace {
    const LIVE: Self = Self {
        stage: STAGE_BOUND,
        poll: POLL_EVERY,
    };
}

/// Where the target is.
pub(crate) enum Located {
    /// The session is live, and this is its identifier. The door remembers which worker was
    /// published for it first: a worker that replaced that one is another worker.
    Live(SessionId),
    /// The registry says the session closed.
    Closed,
    /// The registry holds the session and it has no worker to ask yet.
    Starting,
}

/// What the registry says of the bound session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Standing {
    /// The session closed.
    Closed,
    /// The session lives.
    Lives,
    /// The registry never held the session.
    Unknown,
    /// The registry did not answer.
    Unreached,
}

/// Why a worker was not reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unopened {
    /// No connection was made, or the worker did not prove who it is.
    Unreached,
    /// The worker that answers is not the one the wait was bound to.
    Replaced,
    /// The worker is too old to be asked: it does not state the read.
    Older,
}

/// Why a question was not answered.
pub(crate) enum Failure {
    /// The link broke or the answer could not be read.
    Lost,
    /// The worker refused the question.
    Refused(ProtocolError),
}

/// A connection to the worker of the bound session.
pub(crate) trait Link {
    /// Asks one question and waits for its answer. The caller bounds the wait.
    async fn ask_how_it_ended(
        &mut self,
        params: &SessionCommandResultParams,
    ) -> std::result::Result<SessionCommandResultResult, Failure>;
}

/// What a wait asks of the outside: where the target is, a connection to its worker, and what the
/// registry says of it.
pub(crate) trait Door {
    /// The connection this door makes.
    type Link: Link;

    /// Looks for the target in the caller's environment.
    async fn locate(&self) -> Result<Located>;

    /// Connects to the bound session's worker and proves who it is.
    async fn open(&self, session_id: SessionId) -> std::result::Result<Self::Link, Unopened>;

    /// Asks the registry about the bound session, by its identifier.
    async fn registry(&self, session_id: SessionId) -> Standing;
}

fn host_not_reached() -> CliError {
    CliError::HostUnavailable(Shown::said("the host could not be reached"))
}

fn too_old() -> CliError {
    CliError::refused_in_its_own_words(
        ErrorCode::UnsupportedSchema,
        Shown::said(
            "the worker of this session cannot be asked how a command ended; start a new session",
        ),
    )
}

fn refused(error: &ProtocolError) -> CliError {
    CliError::refused_in_its_own_words(error.code, Shown::said("the host refused the question"))
}

/// What the time running out comes to: the time ran out, or the host was not reached since the
/// last answer.
fn out_of_time(unreached: bool) -> Result<Outcome> {
    if unreached {
        Err(host_not_reached())
    } else {
        Ok(Outcome::NoEnd(NoEnd::TimedOut))
    }
}

/// What one answer comes to, given the serial the wait is bound to.
enum Step {
    Done(Outcome),
    Go,
}

fn step(bound: &mut Option<u64>, answer: &SessionCommandResultResult) -> Step {
    let gone = Step::Done(Outcome::NoEnd(NoEnd::NotAvailable));
    let serial = answer.serial.0.map(U64::get);
    match answer.state {
        CommandResultState::Running | CommandResultState::NoneYet => match (*bound, serial) {
            (None, Some(serial)) => {
                *bound = Some(serial);
                Step::Go
            }
            (Some(held), Some(serial)) if held == serial => Step::Go,
            _ => gone,
        },
        CommandResultState::Busy => Step::Go,
        CommandResultState::Ended => {
            let members = (
                answer.exit_status.0,
                answer.duration_ms.0,
                answer.started_at_ms.0,
                answer.ended_at_ms.0,
            );
            // A wait that has no binding yet takes an end for the serial it names: a new binding
            // is always `running` or `none_yet`, so an end can answer the binding question again
            // only when the worker bound the first one, whose answer was lost, and the command
            // has ended since.
            match (*bound, serial, members) {
                (held, Some(serial), (Some(status), Some(ran), Some(start), Some(end)))
                    if held.is_none_or(|held| held == serial) =>
                {
                    Step::Done(Outcome::Ended(Ended {
                        exit_status: status.get(),
                        duration_ms: ran.get(),
                        started_at_ms: start.get(),
                        ended_at_ms: end.get(),
                    }))
                }
                _ => gone,
            }
        }
        CommandResultState::Gone => gone,
        CommandResultState::Closed => Step::Done(Outcome::NoEnd(NoEnd::Closed)),
        CommandResultState::NoIntegration => Step::Done(Outcome::NoEnd(NoEnd::NoShellIntegration)),
    }
}

/// Waits for the end of the bound command: the whole wait, from the target's discovery to its end.
///
/// A worker that does not answer within its bound has its connection closed, and the registry is
/// asked about the session: a closed session ends the wait, and a living one is asked again over a
/// new connection to the same worker, with the same wait identifier and the same serial, so a lost
/// answer never leads to a binding to a later command, while the worker holds the wait's binding
/// (the newest 256 waits). The deadline is tested after every stage:
/// what a stage gave after it is not taken, and no connection that was made after it is asked.
pub(crate) async fn drive<D: Door>(
    door: &D,
    deadline: &Deadline<'_>,
    pace: Pace,
) -> Result<Outcome> {
    let mut unreached = false;
    let session_id = loop {
        if deadline.passed() {
            return out_of_time(unreached);
        }
        let located = tokio::time::timeout(deadline.bound(pace.stage), door.locate()).await;
        // A reply that comes after the time is up is not taken, whatever it says.
        if deadline.passed() {
            return out_of_time(!matches!(located, Ok(Ok(_))));
        }
        match located {
            Ok(Ok(Located::Live(session_id))) => break session_id,
            Ok(Ok(Located::Closed)) => return Ok(Outcome::NoEnd(NoEnd::Closed)),
            Ok(Ok(Located::Starting)) => unreached = false,
            Ok(Err(error)) => return Err(error),
            Err(_) => unreached = true,
        }
        tokio::time::sleep(pace.poll.min(deadline.left())).await;
    };
    let wait_id = CommandWaitId::new(kr_ipc::new_uuid());
    let mut link: Option<D::Link> = None;
    let mut bound: Option<u64> = None;
    loop {
        if deadline.passed() {
            return out_of_time(unreached);
        }
        if link.is_none() {
            let attempt =
                tokio::time::timeout(deadline.bound(pace.stage), door.open(session_id)).await;
            // A connection that is made after the time is up starts no question.
            if deadline.passed() {
                let answered = matches!(
                    attempt,
                    Ok(Ok(_) | Err(Unopened::Replaced | Unopened::Older))
                );
                return out_of_time(!answered);
            }
            match attempt {
                Ok(Ok(opened)) => link = Some(opened),
                Ok(Err(Unopened::Replaced)) => return Ok(Outcome::NoEnd(NoEnd::NotAvailable)),
                Ok(Err(Unopened::Older)) => return Err(too_old()),
                Ok(Err(Unopened::Unreached)) | Err(_) => unreached = true,
            }
        }
        if let Some(open) = link.as_mut() {
            let params = SessionCommandResultParams {
                session_id,
                wait_id,
                serial: Nullable(bound.map(U64::new)),
            };
            let asked =
                tokio::time::timeout(deadline.bound(pace.stage), open.ask_how_it_ended(&params))
                    .await;
            // After the question and before its answer is taken: a pause may have used the time.
            if deadline.passed() {
                return out_of_time(unreached);
            }
            match asked {
                Ok(Ok(answer)) => {
                    unreached = false;
                    if let Step::Done(outcome) = step(&mut bound, &answer) {
                        return Ok(outcome);
                    }
                }
                Ok(Err(Failure::Refused(error))) => {
                    return match error.code {
                        ErrorCode::SessionClosed => Ok(Outcome::NoEnd(NoEnd::Closed)),
                        ErrorCode::UnknownSession => Ok(Outcome::NoEnd(NoEnd::NotAvailable)),
                        _ => Err(refused(&error)),
                    };
                }
                Ok(Err(Failure::Lost)) | Err(_) => {
                    link = None;
                    unreached = true;
                }
            }
        }
        if unreached {
            let standing =
                tokio::time::timeout(deadline.bound(pace.stage), door.registry(session_id)).await;
            // What the registry says after the time is up is not taken: the worker was not reached.
            if deadline.passed() {
                return Err(host_not_reached());
            }
            match standing {
                Ok(Standing::Closed) => return Ok(Outcome::NoEnd(NoEnd::Closed)),
                Ok(Standing::Unknown) => return Ok(Outcome::NoEnd(NoEnd::NotAvailable)),
                Ok(Standing::Lives | Standing::Unreached) | Err(_) => {}
            }
        }
        tokio::time::sleep(pace.poll.min(deadline.left())).await;
    }
}

impl Link for LocalClient {
    async fn ask_how_it_ended(
        &mut self,
        params: &SessionCommandResultParams,
    ) -> std::result::Result<SessionCommandResultResult, Failure> {
        match self.request(Method::SessionCommandResult, params).await {
            Ok(Ok(value)) => value.to_typed().map_err(|_| Failure::Lost),
            Ok(Err(refusal)) => Err(Failure::Refused(refusal)),
            Err(_) => Err(Failure::Lost),
        }
    }
}

/// The real world of a wait: the descriptors, the worker and the registry of one environment.
struct Real<'a> {
    paths: &'a HostPaths,
    build_id: BuildId,
    environment: KnownEnvironment,
    selector: SessionSelector,
    /// The session the caller runs inside, which it never waits for.
    own: Option<SessionId>,
    /// The worker that was published for the target when it was found. A wait never goes on with
    /// another worker of the same session.
    bound: std::sync::Mutex<Option<WorkerDescriptor>>,
}

impl Real<'_> {
    fn environment_text(&self) -> String {
        self.environment.environment_id.to_string()
    }

    fn unknown() -> CliError {
        CliError::UnknownSession(Shown::said("of that name or number is known here"))
    }
}

impl Door for Real<'_> {
    type Link = LocalClient;

    async fn locate(&self) -> Result<Located> {
        match resolve::find(
            self.paths,
            &self.selector,
            Some(self.environment.environment_id),
        ) {
            Ok((known, descriptor)) => {
                target_allowed(
                    self.environment.environment_id,
                    self.own,
                    (known.environment_id, descriptor.session_id),
                )?;
                let session_id = descriptor.session_id;
                self.bound
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .get_or_insert(descriptor);
                Ok(Located::Live(session_id))
            }
            Err(CliError::UnknownSession(_)) => {
                match resolve::registered(
                    self.paths,
                    &self.selector,
                    Some(&self.environment_text()),
                )
                .await
                {
                    Ok(Registered::Closed { .. }) => Ok(Located::Closed),
                    Ok(Registered::Unpublished { session_id, .. }) => {
                        // The registry was asked in the bound environment alone.
                        target_allowed(
                            self.environment.environment_id,
                            self.own,
                            (self.environment.environment_id, session_id),
                        )?;
                        Ok(Located::Starting)
                    }
                    Err(CliError::UnknownSession(_)) => Err(Self::unknown()),
                    Err(_) => Err(host_not_reached()),
                }
            }
            Err(_) => Err(host_not_reached()),
        }
    }

    async fn open(&self, session_id: SessionId) -> std::result::Result<LocalClient, Unopened> {
        let (_, descriptor) = resolve::find(
            self.paths,
            &SessionSelector::Identifier(session_id),
            Some(self.environment.environment_id),
        )
        .map_err(|_| Unopened::Unreached)?;
        let first = self
            .bound
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if first.is_some_and(|first| {
            first.worker_public_key != descriptor.worker_public_key
                || first.process_start_identity != descriptor.process_start_identity
        }) {
            return Err(Unopened::Replaced);
        }
        let client = resolve::open_worker(&descriptor, self.build_id.clone())
            .await
            .map_err(|_| Unopened::Unreached)?;
        let stated =
            kr_protocol::ids::CapabilityId::new(kr_protocol::local::SESSION_COMMAND_RESULT_READ)
                .is_ok_and(|capability| {
                    client.acknowledgement().capabilities.contains(&capability)
                });
        if stated {
            Ok(client)
        } else {
            Err(Unopened::Older)
        }
    }

    async fn registry(&self, session_id: SessionId) -> Standing {
        match resolve::registered(
            self.paths,
            &SessionSelector::Identifier(session_id),
            Some(&self.environment_text()),
        )
        .await
        {
            Ok(Registered::Closed { .. }) => Standing::Closed,
            Ok(Registered::Unpublished { .. }) => Standing::Lives,
            Err(CliError::UnknownSession(_)) => Standing::Unknown,
            Err(_) => Standing::Unreached,
        }
    }
}

/// Who the caller is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Caller {
    /// A process of this session.
    Inside(SessionId),
    /// A plain terminal of the same person, outside every session.
    Outside,
}

/// Decides who the caller is from what the door read: the claim that the workers made on the
/// process, and whether a variable that a session sets for its processes is set here.
///
/// A process that no worker claims is outside every session only where none of those variables is
/// set. Where the claim could not be established, or a variable is set and no worker claims the
/// process, the wait does not start: nothing falls back to a default.
pub(crate) fn caller_standing(
    membership: Membership,
    is_set: impl Fn(&str) -> bool,
) -> Result<Caller> {
    match membership {
        Membership::Inside(session_id) => Ok(Caller::Inside(session_id)),
        Membership::Outside => {
            if is_set(resolve::SESSION_VARIABLE) || is_set(resolve::ATTACHMENT_VARIABLE) {
                Err(host_not_reached())
            } else {
                Ok(Caller::Outside)
            }
        }
        Membership::Unknown(_) | Membership::Unreadable(_) => Err(host_not_reached()),
    }
}

/// Decides whether a wait goes on with a target the door found, from the environment the wait is
/// bound to, the session the caller runs inside, if any, and the environment and identifier of the
/// target.
///
/// The environment comes first: a session of another environment is answered as one that does
/// not exist, with the same words as any other, whatever session the caller runs inside. A
/// session cannot wait for a command of its own.
pub(crate) fn target_allowed(
    bound: EnvironmentId,
    own: Option<SessionId>,
    found: (EnvironmentId, SessionId),
) -> Result<()> {
    let (environment_id, session_id) = found;
    if environment_id != bound {
        return Err(Real::unknown());
    }
    if Some(session_id) == own {
        return Err(CliError::Usage(Shown::said(
            "a session cannot wait for a command of its own",
        )));
    }
    Ok(())
}

/// The environment the caller's wait acts in, and the session the caller runs inside, if any.
///
/// A caller inside a session acts in that session's environment. A caller outside any session, a
/// plain terminal of the same person, acts in this installation's own.
async fn caller_environment(
    paths: &HostPaths,
    build_id: &BuildId,
) -> Result<(EnvironmentId, Option<SessionId>)> {
    let standing = caller_standing(bind::membership_together(build_id).await, |name| {
        std::env::var_os(name).is_some()
    })?;
    match standing {
        Caller::Inside(session_id) => {
            let (known, _) = resolve::find(paths, &SessionSelector::Identifier(session_id), None)
                .map_err(|_| host_not_reached())?;
            Ok((known.environment_id, Some(session_id)))
        }
        Caller::Outside => Ok((own_environment(paths)?, None)),
    }
}

/// This installation's own environment, where a caller outside every session acts. What the host
/// cannot read is said in the fixed words of a host not reached, and names no path or identifier.
fn own_environment(paths: &HostPaths) -> Result<EnvironmentId> {
    resolve::select(paths, None)
        .map(|known| known.environment_id)
        .map_err(|_| host_not_reached())
}

/// The environment `bound` names, as this host knows it: one that the host does not list is not
/// known, in the words of any other session that is not known.
fn bound_environment(paths: &HostPaths, bound: EnvironmentId) -> Result<KnownEnvironment> {
    resolve::environments(paths)
        .map_err(|_| host_not_reached())?
        .into_iter()
        .find(|known| known.environment_id == bound)
        .ok_or_else(Real::unknown)
}

/// Runs `kr wait`: waits for the end of the command of the named session and prints how it ended.
///
/// # Errors
///
/// Returns a usage failure for a time or a session the command cannot read, and for a wait on the
/// caller's own session; a failure to reach the host; the refusal of a host too old to be asked;
/// and the worker's refusal of the question.
pub async fn wait_and_report(
    paths: &HostPaths,
    session: &str,
    timeout: Option<&str>,
    json: bool,
) -> Result<Completion> {
    let time = timeout.map_or(Ok(DEFAULT_TIMEOUT), parse_timeout)?;
    let selector = SessionSelector::parse(session)?;
    let clock = SystemContinuousClock::new();
    let deadline = Deadline::start(&clock, time);
    let build_id = crate::build_id();
    until_signalled(json, async {
        let Some((environment, own)) =
            found_environment(&deadline, caller_environment(paths, &build_id), |bound| {
                bound_environment(paths, bound)
            })
            .await?
        else {
            return Ok(Outcome::NoEnd(NoEnd::TimedOut));
        };
        let door = Real {
            paths,
            build_id: build_id.clone(),
            environment,
            selector,
            own,
            bound: std::sync::Mutex::new(None),
        };
        drive(&door, &deadline, Pace::LIVE).await
    })
    .await
}

/// The environment the wait acts in, found in two stages, and the session the caller runs inside,
/// if any: the caller's own environment, then the one it names as this host knows it. None when
/// the time ran out first.
///
/// The deadline is tested after each stage, before its result is taken and before the next stage
/// starts, as `drive` tests it after each of its own: a stage that fails after the time is up gives
/// the time running out, not its failure.
async fn found_environment(
    deadline: &Deadline<'_>,
    caller: impl Future<Output = Result<(EnvironmentId, Option<SessionId>)>>,
    known: impl FnOnce(EnvironmentId) -> Result<KnownEnvironment>,
) -> Result<Option<(KnownEnvironment, Option<SessionId>)>> {
    let bound = tokio::time::timeout(deadline.bound(STAGE_BOUND), caller).await;
    if deadline.passed() {
        return Ok(None);
    }
    let (environment, own) = bound.map_err(|_| host_not_reached())??;
    let environment = known(environment);
    if deadline.passed() {
        return Ok(None);
    }
    Ok(Some((environment?, own)))
}

/// Runs `waited` until it ends or a signal comes, and gives the end of whichever came first. The
/// watchers of the three signals are installed here, before `waited` is polled and so before its
/// first stage, so a signal that comes while a stage works is kept for the end of that stage, and
/// prints the last line then; a signal that was ignored when the command started has no watcher.
async fn until_signalled(
    json: bool,
    waited: impl Future<Output = Result<Outcome>>,
) -> Result<Completion> {
    let mut signals = Interrupts::watch();
    tokio::select! {
        outcome = waited => finish(outcome?, json),
        signal = signals.next() => Ok(interrupted(signal, json)),
    }
}

/// Prints how the wait ended, and gives the exit.
fn finish(outcome: Outcome, json: bool) -> Result<Completion> {
    say(outcome, json);
    Ok(match outcome {
        Outcome::Ended(_) => Completion::Done,
        Outcome::NoEnd(why) => Completion::Reported(CliError::NoEnd(why)),
    })
}

fn say(outcome: Outcome, json: bool) {
    if json {
        output::document(&outcome.document());
    } else {
        output::say(&outcome.line());
    }
}

/// The signal that ended a wait.
#[cfg(unix)]
type Signal = std::os::raw::c_int;
#[cfg(windows)]
type Signal = ();

/// The watchers of an interrupt, a hang-up and a terminate. A signal that cannot be caught keeps
/// its own action, and so does one that was ignored when the process started: a wait that a script
/// put in the background, or `nohup` started, is not ended by the hang-up of its terminal.
#[cfg(unix)]
struct Interrupts {
    interrupt: Option<tokio::signal::unix::Signal>,
    hangup: Option<tokio::signal::unix::Signal>,
    terminate: Option<tokio::signal::unix::Signal>,
}

#[cfg(unix)]
impl Interrupts {
    /// Installs the three watchers now.
    fn watch() -> Self {
        use tokio::signal::unix::{SignalKind, signal};

        /// Catches `number`, unless it is ignored: a handler would replace that disposition.
        fn watch(number: Signal, kind: SignalKind) -> Option<tokio::signal::unix::Signal> {
            if crate::platform::is_ignored(number) {
                None
            } else {
                signal(kind).ok()
            }
        }
        Self {
            interrupt: watch(libc::SIGINT, SignalKind::interrupt()),
            hangup: watch(libc::SIGHUP, SignalKind::hangup()),
            terminate: watch(libc::SIGTERM, SignalKind::terminate()),
        }
    }

    /// Waits for the first of the three, and gives its number.
    async fn next(&mut self) -> Signal {
        async fn next(signal: &mut Option<tokio::signal::unix::Signal>) {
            match signal {
                Some(signal) => {
                    signal.recv().await;
                }
                None => std::future::pending().await,
            }
        }
        tokio::select! {
            () = next(&mut self.interrupt) => libc::SIGINT,
            () = next(&mut self.hangup) => libc::SIGHUP,
            () = next(&mut self.terminate) => libc::SIGTERM,
        }
    }
}

/// The watchers of a console interrupt and a console break, which are the signals a Windows
/// process has.
#[cfg(windows)]
struct Interrupts {
    interrupt: Option<tokio::signal::windows::CtrlC>,
    stop: Option<tokio::signal::windows::CtrlBreak>,
}

#[cfg(windows)]
impl Interrupts {
    /// Installs the two watchers now.
    fn watch() -> Self {
        Self {
            interrupt: tokio::signal::windows::ctrl_c().ok(),
            stop: tokio::signal::windows::ctrl_break().ok(),
        }
    }

    /// Waits for the first of the two.
    async fn next(&mut self) -> Signal {
        async fn next(signal: &mut Option<tokio::signal::windows::CtrlC>) {
            match signal {
                Some(signal) => {
                    signal.recv().await;
                }
                None => std::future::pending().await,
            }
        }
        async fn next_break(signal: &mut Option<tokio::signal::windows::CtrlBreak>) {
            match signal {
                Some(signal) => {
                    signal.recv().await;
                }
                None => std::future::pending().await,
            }
        }
        tokio::select! {
            () = next(&mut self.interrupt) => (),
            () = next_break(&mut self.stop) => (),
        }
    }
}

/// Prints the last line, then ends the process the way the signal would have ended it, so that a
/// loop that called this command stops. On Windows, where a process is not ended by a signal, it
/// ends with the status the console gives a process that an interrupt ended.
fn interrupted(signal: Signal, json: bool) -> Completion {
    say(Outcome::NoEnd(NoEnd::Interrupted), json);
    #[cfg(unix)]
    crate::platform::end_by_signal(signal);
    #[cfg(windows)]
    {
        let () = signal;
        // STATUS_CONTROL_C_EXIT.
        std::process::exit(0xC000_013A_u32 as i32)
    }
}

#[cfg(test)]
mod tests;
