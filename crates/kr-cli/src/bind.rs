//! Finding the session this process is running in, and calling its worker.
//!
//! A command does not decide which session it is in. It finds candidate sessions from the
//! descriptors this host publishes, connects to each one's worker and asks; the worker answers
//! from the kernel's own record of the calling process. `KR_SESSION` only changes the order
//! candidates are tried in, which is what section 11 means by a lookup hint rather than a
//! credential.
//!
//! Two questions are asked this way. [`discover`] is the contact helper's: which session holds
//! this process, and outside every candidate the answer is `NOT_IN_KR_SESSION` with the setup
//! instruction, and nothing has been created anywhere. [`membership`] is a guard's: whether this
//! process is inside any session at all, answered conservatively, so that anything which cannot
//! be established is neither inside nor outside.

use kr_client::shown;
use kr_client::shown::Shown;
use std::time::Duration;

use kr_ipc::client::LocalClient;
use kr_ipc::identity::ProcessState;
use kr_protocol::envelope::{ActionTarget, ParamsValue};
use kr_protocol::error::ErrorCode;
use kr_protocol::ids::{ActionId, BuildId, QuestionId, SessionId};
use kr_protocol::method::Method;
use kr_protocol::question::{CallerToken, QuestionReadOwnParams};
use kr_protocol::scalars::Nullable;
use kr_protocol::worker::WorkerDescriptor;

use crate::error::{CliError, Result};

/// The instruction a caller outside a session is given.
pub const SETUP_INSTRUCTION: &str =
    "start this agent inside a KalaReach session: run `kr new --attach` and launch it there";

/// One session this helper is bound to.
#[derive(Clone)]
pub struct Bound {
    /// The worker that owns it.
    pub descriptor: WorkerDescriptor,
}

impl Bound {
    /// Returns the session identity.
    #[must_use]
    pub fn session_id(&self) -> SessionId {
        self.descriptor.session_id
    }

    /// Returns the target every request to this worker names.
    #[must_use]
    pub fn target(&self) -> ActionTarget {
        crate::attach::target(&self.descriptor)
    }
}

/// Connects to a worker and proves it is the one the descriptor names.
///
/// # Errors
///
/// Returns an error when the endpoint cannot be reached or the challenge fails.
pub async fn open(bound: &Bound, build_id: BuildId) -> Result<LocalClient> {
    crate::resolve::open_worker(&bound.descriptor, build_id).await
}

/// Connects to a worker for a tool call, and refuses a worker of another release.
///
/// Discovery sends every worker the probe whose shape never changes, so it opens a worker of any
/// level with [`open()`]. A call writes in the shape of this release: a worker of another level
/// answers in a shape the tools do not read, and no tool of its release was started in their
/// place, so the call says so and sends nothing.
///
/// # Errors
///
/// Returns an error when the endpoint cannot be reached or the challenge fails, and
/// [`CliError::Refused`] with `UNSUPPORTED_SCHEMA` for a worker of another level.
pub async fn open_for_a_call(bound: &Bound, build_id: BuildId) -> Result<LocalClient> {
    let client = open(bound, build_id).await?;
    if let Some(other) = crate::helper::Other::of(client.acknowledgement().build.as_ref()) {
        return Err(CliError::Refused(kr_client::error::refusal(
            ErrorCode::UnsupportedSchema,
            crate::helper::Unread {
                display: bound.descriptor.display_number.get(),
                other,
            }
            .said("agent-tools"),
        )));
    }
    Ok(client)
}

/// Finds the session this process is running in.
///
/// Every live session is a candidate, and the session named by `KR_SESSION` is tried first. A
/// candidate is accepted when its worker recognises this process as one of its own, which is a
/// question only the worker can answer.
///
/// # Errors
///
/// Returns [`CliError::Refused`] with `NOT_IN_KR_SESSION` when no session holds this process.
pub async fn discover(build_id: &BuildId) -> Result<Bound> {
    let paths = kr_ipc::paths::HostPaths::discover()?;
    let named = crate::resolve::current_session();
    let mut candidates: Vec<WorkerDescriptor> = Vec::new();
    for known in crate::resolve::environments(&paths)? {
        for entry in kr_ipc::descriptor::read_all(&known.paths)? {
            if let Ok(descriptor) = entry.descriptor {
                candidates.push(descriptor);
            }
        }
    }
    // The hint decides the order and nothing else. A forged one reaches a worker that refuses it.
    candidates.sort_by_key(|descriptor| u8::from(named.as_ref() != Some(&descriptor.session_id)));
    for descriptor in candidates {
        let bound = Bound { descriptor };
        if probes_bound(&bound, build_id.clone()).await {
            return Ok(bound);
        }
    }
    Err(CliError::Refused(kr_client::error::refusal(
        ErrorCode::NotInKrSession,
        shown!(
            "this process is not inside a KalaReach session. {}",
            SETUP_INSTRUCTION
        ),
    )))
}

/// Whether this process is inside a KalaReach session, as every live session's worker answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Membership {
    /// Every live session's worker said this process is not one of its own.
    Outside,
    /// A session's worker recognised this process as one of its own.
    Inside(SessionId),
    /// A worker did not say: one the kernel reports running that gave neither answer or could not
    /// establish one. The reason names its session, and the session answering or ending is what
    /// settles it.
    Unknown(Shown),
    /// What the host records of its sessions could not be read, so no worker is waited for: this
    /// host's directories, this boot or the list of environments, an environment's sessions, a
    /// session descriptor, or whether a session's worker is running, which the kernel would not
    /// say and the walk therefore asks the worker nothing about. The reason says which, and what
    /// settles it is the records becoming readable or the session ending, not a worker answering.
    Unreadable(Shown),
}

/// How long one worker is given to say whether this process is its own.
pub const MEMBERSHIP_PROBE_DEADLINE: Duration = Duration::from_secs(5);

/// What a walk over the sessions' descriptors found, in the order it found it.
enum Walked {
    /// A worker that is live: its descriptor names this boot and the kernel reports its process
    /// running.
    Worker(WorkerDescriptor),
    /// What the host records could not be read, with the reason: the records of its sessions, or
    /// whether a worker that could hold this process is running.
    Unreadable(Shown),
}

/// Walks every environment's descriptors and says which workers are live and what could not be
/// established. A worker from another boot, or whose process has ended, holds nothing and is
/// passed over. A walk that cannot be made at all, because this host's directories, this boot or
/// the list of environments cannot be read, is the one [`Walked::Unreadable`] it leaves.
fn walk() -> Vec<Walked> {
    match kr_ipc::paths::HostPaths::discover() {
        Ok(paths) => walk_in(&paths),
        Err(error) => vec![Walked::Unreadable(shown!(
            "this host's directories cannot be found: {}",
            Shown::ipc(&error)
        ))],
    }
}

/// [`walk`] of the host whose directories are `paths`.
fn walk_in(paths: &kr_ipc::paths::HostPaths) -> Vec<Walked> {
    let boot = match kr_ipc::identity::boot_identity() {
        Ok(boot) => boot,
        Err(error) => {
            return vec![Walked::Unreadable(shown!(
                "this boot cannot be identified: {}",
                Shown::ipc(&error)
            ))];
        }
    };
    let environments = match every_environment(paths) {
        Ok(environments) => environments,
        Err(why) => return vec![Walked::Unreadable(why)],
    };
    let mut walked = Vec::new();
    for known in environments {
        let entries = match kr_ipc::descriptor::read_all(&known.paths) {
            Ok(entries) => entries,
            Err(error) => {
                walked.push(Walked::Unreadable(shown!(
                    "the sessions of environment {} cannot be listed: {}",
                    known.environment_id,
                    Shown::ipc(&error)
                )));
                continue;
            }
        };
        for entry in entries {
            let descriptor = match entry.descriptor {
                Ok(descriptor) => descriptor,
                // The reason is the descriptor reader's own text about a file it found, and is not
                // repeated: which file, and that it could not be read, is what establishes nothing.
                Err(_) => {
                    walked.push(Walked::Unreadable(shown!(
                        "the session descriptor {} cannot be read",
                        Shown::stored(&entry.path, &[], &["kr"])
                    )));
                    continue;
                }
            };
            if descriptor.boot_identity != boot {
                continue;
            }
            let state = kr_ipc::identity::process_state(&descriptor.process_start_identity);
            walked.extend(by_process_state(descriptor, &state));
        }
    }
    walked
}

/// What a worker's descriptor comes to once the kernel has said whether its process runs: a worker
/// that runs, nothing for one that has ended, and, for one whose process the kernel would not
/// describe, records that could not be read: the worker is not asked, so it cannot answer.
fn by_process_state(descriptor: WorkerDescriptor, state: &ProcessState) -> Option<Walked> {
    match state {
        ProcessState::Ended => None,
        ProcessState::Unknown { .. } => Some(Walked::Unreadable(shown!(
            "whether the worker of session {} is running cannot be read",
            descriptor.session_id
        ))),
        ProcessState::Running => Some(Walked::Worker(descriptor)),
    }
}

/// What one live worker said, within [`MEMBERSHIP_PROBE_DEADLINE`].
async fn answered(descriptor: WorkerDescriptor, build_id: BuildId) -> Probe {
    let bound = Bound { descriptor };
    tokio::time::timeout(MEMBERSHIP_PROBE_DEADLINE, probe(&bound, build_id))
        .await
        .unwrap_or_else(|_| Probe::Silent(Shown::said("it did not answer in time")))
}

/// The reason that a worker that gave neither answer leaves the membership unknown.
fn silent(session_id: SessionId, why: &Shown) -> Shown {
    shown!(
        "the worker of session {} did not say whether this process is its own: {}",
        session_id,
        *why
    )
}

/// Asks every live session's worker whether this process is inside its session.
///
/// A worker counts as live when its descriptor names this boot and the kernel reports its process
/// running: a worker from another boot, or whose process has ended, holds nothing and is passed
/// over. Only when every live worker has established that this process is not its own is the
/// answer [`Membership::Outside`]; a worker that says it is makes the answer
/// [`Membership::Inside`], and anything else leaves it unknown: a worker that could not establish it
/// is [`Membership::Unknown`], and records that could not be read are [`Membership::Unreadable`].
pub async fn membership(build_id: &BuildId) -> Membership {
    let mut unknown = None;
    for item in walk() {
        match item {
            Walked::Unreadable(why) => {
                unknown.get_or_insert(Membership::Unreadable(why));
            }
            Walked::Worker(descriptor) => {
                let session_id = descriptor.session_id;
                match answered(descriptor, build_id.clone()).await {
                    Probe::Inside => return Membership::Inside(session_id),
                    Probe::Outside => {}
                    Probe::Silent(why) => {
                        unknown.get_or_insert(Membership::Unknown(silent(session_id, &why)));
                    }
                }
            }
        }
    }
    unknown.unwrap_or(Membership::Outside)
}

/// Asks every live session's worker at once, as [`membership`] asks them in turn, and answers as
/// it does: the first worker that says this process is its own ends the question, and the wait for
/// the others is one [`MEMBERSHIP_PROBE_DEADLINE`] and not one for each worker.
pub async fn membership_together(build_id: &BuildId) -> Membership {
    let build_id = build_id.clone();
    ask_together(walk(), move |descriptor| {
        answered(descriptor, build_id.clone())
    })
    .await
}

/// How long a window gives the worker of the session `KR_SESSION` names to say whether this process
/// is its own.
pub const WINDOW_PROBE_DEADLINE: Duration = Duration::from_secs(1);

/// Whether this process is inside the one session that `KR_SESSION` names, for a window that has to
/// tell a variable it inherited from a session that has gone from one that is true.
///
/// The descriptors are walked as [`membership`] walks them: a worker whose process has ended is no
/// candidate, so a session that has gone is [`Membership::Outside`] at once, with no wait and no
/// question. A worker that is live is asked once, within [`WINDOW_PROBE_DEADLINE`]. Another
/// session's worker is never asked. Where the variable names no session, or the named one has no
/// live worker, the answer is `Outside`; a walk that could not read what it needed and found the
/// named worker nowhere is `Unreadable`.
pub async fn membership_of_the_named_session(build_id: &BuildId) -> Membership {
    let Some(named) = crate::resolve::current_session() else {
        return Membership::Outside;
    };
    let mut unreadable = None;
    for item in walk() {
        match item {
            Walked::Unreadable(why) => {
                unreadable.get_or_insert(Membership::Unreadable(why));
            }
            Walked::Worker(descriptor) if descriptor.session_id == named => {
                let bound = Bound { descriptor };
                let answer =
                    tokio::time::timeout(WINDOW_PROBE_DEADLINE, probe(&bound, build_id.clone()))
                        .await
                        .unwrap_or_else(|_| {
                            Probe::Silent(Shown::said("it did not answer in time"))
                        });
                return match answer {
                    Probe::Inside => Membership::Inside(named),
                    Probe::Outside => Membership::Outside,
                    Probe::Silent(why) => Membership::Unknown(silent(named, &why)),
                };
            }
            Walked::Worker(_) => {}
        }
    }
    unreadable.unwrap_or(Membership::Outside)
}

/// Starts the question to every worker in `walked` before it waits for any answer, and reads the
/// answers as [`membership`] does. `ask` is how one worker is asked.
async fn ask_together<F, Fut>(walked: Vec<Walked>, ask: F) -> Membership
where
    F: Fn(WorkerDescriptor) -> Fut,
    Fut: std::future::Future<Output = Probe> + Send + 'static,
{
    let mut asking = tokio::task::JoinSet::new();
    let mut slots = Vec::with_capacity(walked.len());
    for (place, item) in walked.into_iter().enumerate() {
        slots.push(match item {
            Walked::Unreadable(why) => Slot::Unknown(Membership::Unreadable(why)),
            Walked::Worker(descriptor) => {
                let session_id = descriptor.session_id;
                let question = ask(descriptor);
                asking.spawn(async move { (place, question.await) });
                Slot::Asked(session_id, None)
            }
        });
    }
    while let Some(joined) = asking.join_next().await {
        // A probe that panicked or was aborted gave no answer, which leaves its slot unsaid.
        let Ok((place, answer)) = joined else {
            continue;
        };
        if let Probe::Inside = answer
            && let Slot::Asked(session_id, _) = &slots[place]
        {
            return Membership::Inside(*session_id);
        }
        if let Slot::Asked(_, said) = &mut slots[place] {
            *said = Some(answer);
        }
    }
    let mut unknown = None;
    for slot in slots {
        match slot {
            Slot::Unknown(membership) => {
                unknown.get_or_insert(membership);
            }
            Slot::Asked(_, Some(Probe::Outside)) => {}
            Slot::Asked(session_id, Some(Probe::Silent(why))) => {
                unknown.get_or_insert(Membership::Unknown(silent(session_id, &why)));
            }
            Slot::Asked(session_id, _) => {
                unknown.get_or_insert(Membership::Unknown(silent(
                    session_id,
                    &Shown::said("its probe did not end with an answer"),
                )));
            }
        }
    }
    unknown.unwrap_or(Membership::Outside)
}

/// A place in the order of a walk: what could not be established, or a worker and what it said.
enum Slot {
    /// What could not be established, as the answer it leaves.
    Unknown(Membership),
    Asked(SessionId, Option<Probe>),
}

/// Refuses unless this process is outside every KalaReach session.
///
/// A command that reads or shows something only the person at a terminal may hold, such as a
/// recovery kit or a host's first confirmation, would put it into a session's output, which the
/// session's worker keeps and an agent in it can read. So it runs outside every session, and the
/// guard takes no one's word for it: `KR_SESSION` and `KR_ATTACHMENT` refuse at once, and otherwise
/// every live session's worker is asked ([`membership`]), so a process whose environment was
/// cleaned is still found inside. Whatever cannot be established refuses too.
///
/// `because` says why this command stays outside a session. A refusal that finds this process
/// inside one ends with where to run the command instead ([`where_to_run`]); one that cannot
/// establish it does not, since another terminal is no remedy for that. The guard is not
/// isolation from other code running as the same user, which section 10 also says; it stops a
/// command started by accident inside a session.
///
/// # Errors
///
/// Returns a refusal with `PERMISSION_DENIED` when this process is inside a session, or when whether
/// it is cannot be established.
pub async fn require_outside(build_id: &BuildId, because: &'static str) -> Result<()> {
    for variable in [
        crate::resolve::SESSION_VARIABLE,
        crate::resolve::ATTACHMENT_VARIABLE,
    ] {
        if std::env::var_os(variable).is_some() {
            return Err(inside(shown!(
                "{} is set, so this is inside a KalaReach session; {}. {}",
                variable,
                because,
                where_to_run()
            )));
        }
    }
    match membership(build_id).await {
        Membership::Outside => Ok(()),
        Membership::Inside(session_id) => Err(inside(shown!(
            "this process is inside session {}; {}. {}",
            session_id,
            because,
            where_to_run()
        ))),
        Membership::Unknown(why) | Membership::Unreadable(why) => Err(inside(shown!(
            "whether this process is inside a KalaReach session cannot be established ({}); {}",
            why,
            because
        ))),
    }
}

/// Where a command that is refused inside a session is run instead, said to the person it refuses:
/// the one way to a plain terminal ([`crate::terminal_profile::plain_window`]), the same words in
/// every refusal that has another terminal as its remedy. A refusal that says it is not known
/// whether this is inside a session has no such remedy and does not say it.
fn where_to_run() -> Shown {
    shown!("Run it in {}.", crate::terminal_profile::plain_window())
}

/// Refuses a command that ends or restarts the control daemon where it is run from inside a
/// session, which is an accident and not an attack: code that runs as this account can end the
/// daemon with the platform's own tools, and this guard does not claim to stop it.
///
/// `KR_SESSION` or `KR_ATTACHMENT` set here refuses at once. Otherwise every live session's worker
/// is asked at once ([`membership_together`]) whether this process is inside its session, so that
/// a process whose environment was cleaned is still found; the command is refused when one says it
/// is. A worker that cannot say lets the command go on, where [`require_outside`] refuses: a host
/// that has to be restarted may hold a worker that does not answer.
///
/// `command` is the command as a person types it, and `what_goes_on` is what the refusal says of
/// the sessions meanwhile.
///
/// # Errors
///
/// Returns a refusal with `PERMISSION_DENIED`, in its own words, that says nothing was stopped.
pub async fn require_outside_to_end_a_daemon(
    build_id: &BuildId,
    command: &'static str,
    what_goes_on: &'static str,
) -> Result<()> {
    match found_inside(build_id).await {
        Some(found) => Err(inside(shown!(
            "{} runs outside a KalaReach session, and {}. {} Nothing was stopped. {}",
            command,
            found,
            where_to_run(),
            what_goes_on
        ))),
        None => Ok(()),
    }
}

/// Where a command that starts the disclosed desktop checks is run, which is outside every session,
/// the place an agent runs: the checks are the person's to ask for, and the file they read is the
/// person's to name.
///
/// The guard stops a command started by accident inside a session; as [`require_outside`] says, it
/// is not isolation from other code running as the same user. `KR_SESSION` or `KR_ATTACHMENT` set
/// here refuses at once. Otherwise every live session's worker is asked at once
/// ([`membership_together`]) whether this process is inside its session, and the command goes on
/// only where every one says it is not (`outside_to_run_the_checks`): a worker that cannot say
/// refuses it, as [`require_outside`] does, since nothing here needs a host that cannot answer.
///
/// # Errors
///
/// Returns a refusal with `PERMISSION_DENIED`, in its own words, that says no checks were run.
pub async fn require_outside_to_run_the_checks(build_id: &BuildId) -> Result<()> {
    if let Some(found) = variable_set_here() {
        return Err(refused_to_run_the_checks(&found));
    }
    outside_to_run_the_checks(membership_together(build_id).await)
}

/// What the answer of the sessions' workers comes to for a command that starts the checks: it goes
/// on only where every worker said this process is not its own.
fn outside_to_run_the_checks(membership: Membership) -> Result<()> {
    match membership {
        Membership::Outside => Ok(()),
        Membership::Inside(session_id) => Err(refused_to_run_the_checks(&shown!(
            "this process is inside session {}",
            session_id
        ))),
        // Another terminal is no remedy: every terminal gets this refusal until the worker that could
        // not say answers or its session has ended.
        Membership::Unknown(why) => Err(inside(shown!(
            "kr host desktop-checks runs outside a KalaReach session. It is not known whether this \
             terminal is inside a KalaReach session ({}). Run the checks again when that session \
             answers or has ended. No checks were run.",
            why
        ))),
        // No session is named: the records that say which sessions there are cannot be read, and
        // the remedy is the reason's own, since `kr doctor` does not see every one of them (a
        // folder this process cannot read, another installation's environment, a descriptor that
        // became unreadable after the daemon started, the boot identity).
        Membership::Unreadable(why) => Err(inside(shown!(
            "kr host desktop-checks runs outside a KalaReach session. It is not known whether this \
             terminal is inside a KalaReach session ({}). Repair or remove what the reason names, \
             then run the checks again. No checks were run.",
            why
        ))),
    }
}

/// The refusal of the command that starts the checks, ended with where to run it.
fn refused_to_run_the_checks(found: &Shown) -> CliError {
    inside(shown!(
        "kr host desktop-checks runs outside a KalaReach session, and {}. {} No checks were run.",
        *found,
        where_to_run()
    ))
}

/// How this process is found to be inside a session by what is set in its environment, said as the
/// end of a clause: `KR_SESSION` or `KR_ATTACHMENT` set here.
pub(crate) fn variable_set_here() -> Option<Shown> {
    [
        crate::resolve::SESSION_VARIABLE,
        crate::resolve::ATTACHMENT_VARIABLE,
    ]
    .into_iter()
    .find(|variable| std::env::var_os(variable).is_some())
    .map(|variable| shown!("{} is set here", variable))
}

/// How this process is found to be inside a session, said as the end of a clause, or `None` where
/// no session claims it. `KR_SESSION` or `KR_ATTACHMENT` set here is found at once; otherwise every
/// live session's worker is asked at once ([`membership_together`]), and a worker that cannot say
/// finds nothing.
async fn found_inside(build_id: &BuildId) -> Option<Shown> {
    if let Some(found) = variable_set_here() {
        return Some(found);
    }
    match membership_together(build_id).await {
        Membership::Inside(session_id) => {
            Some(shown!("this process is inside session {}", session_id))
        }
        Membership::Outside | Membership::Unknown(_) | Membership::Unreadable(_) => None,
    }
}

fn inside(message: Shown) -> CliError {
    CliError::refused_in_its_own_words(ErrorCode::PermissionDenied, message)
}

/// Lists every environment this host has a directory for, and fails where one cannot be read.
///
/// [`crate::resolve::environments`] passes over a directory whose identity it cannot read, which is
/// right for a command acting on the environments it can reach. A guard cannot: a session in an
/// environment nobody listed is a session nobody asked. So a listing that fails, an entry that
/// cannot be inspected, a link where an environment's directory would be, and a directory whose
/// identity cannot be read each make the answer unknown. A plain file there is not an
/// environment.
fn every_environment(
    paths: &kr_ipc::paths::HostPaths,
) -> std::result::Result<Vec<crate::resolve::KnownEnvironment>, Shown> {
    let installation = paths.open_environment_id().map_err(|error| {
        shown!(
            "this installation's environment cannot be read: {}",
            Shown::ipc(&error)
        )
    })?;
    let mut found = vec![crate::resolve::KnownEnvironment {
        environment_id: installation,
        paths: paths.environment(installation),
    }];
    let root = paths.state_root().join("environments");
    let entries = match std::fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(found),
        Err(error) => {
            return Err(shown!(
                "{} cannot be listed: {}",
                Shown::within(paths.state_root(), "environments"),
                Shown::io(&error)
            ));
        }
    };
    for entry in entries {
        let entry = entry.map_err(|error| {
            shown!(
                "{} cannot be listed: {}",
                Shown::within(paths.state_root(), "environments"),
                Shown::io(&error)
            )
        })?;
        let path = entry.path();
        let kind = entry.file_type().map_err(|error| {
            shown!(
                "{} cannot be inspected: {}",
                Shown::stored(&path, &[], &[]),
                Shown::io(&error)
            )
        })?;
        if kind.is_symlink() {
            return Err(shown!(
                "{} is a link where an environment's directory would be",
                Shown::stored(&path, &[], &[])
            ));
        }
        if !kind.is_dir() {
            continue;
        }
        let environment_id = kr_ipc::paths::read_environment_marker(&path).map_err(|error| {
            shown!(
                "the environment at {} cannot be identified: {}",
                Shown::stored(&path, &[], &[]),
                Shown::ipc(&error)
            )
        })?;
        if found
            .iter()
            .any(|known| known.environment_id == environment_id)
        {
            continue;
        }
        found.push(crate::resolve::KnownEnvironment {
            environment_id,
            paths: paths.environment(environment_id),
        });
    }
    Ok(found)
}

/// What one worker said about this process.
enum Probe {
    /// It is this worker's own.
    Inside,
    /// It is not.
    Outside,
    /// The worker gave neither answer, for the reason given.
    Silent(Shown),
}

/// Asks one worker whether this process is inside its session, taking only a binding answer.
async fn probes_bound(bound: &Bound, build_id: BuildId) -> bool {
    matches!(probe(bound, build_id).await, Probe::Inside)
}

/// Asks one worker whether this process is inside its session.
///
/// The probe reads a question that does not exist, and the worker binds the caller before it looks
/// anything up. One that establishes this process is not its own answers `NOT_IN_KR_SESSION`; one
/// that holds it answers that the question is unknown; one that cannot establish either answers
/// `RESOURCE_UNAVAILABLE`, saying which reading failed. Nothing is created in any case.
async fn probe(bound: &Bound, build_id: BuildId) -> Probe {
    let mut client = match open(bound, build_id).await {
        Ok(client) => client,
        Err(error) => return Probe::Silent(shown!("{}", error)),
    };
    let params = QuestionReadOwnParams {
        session_id: bound.session_id(),
        question_id: QuestionId::new(kr_ipc::new_uuid()),
        caller_token: CallerToken::new(vec![0; kr_protocol::question::CALLER_TOKEN_BYTES]),
        wait_ms: Nullable::null(),
    };
    // Only a recognised binding outcome counts. A worker that holds this process answers that the
    // question is unknown, which is `PERMISSION_DENIED`; one that established it does not hold it
    // answers `NOT_IN_KR_SESSION`. Anything else - a worker that could not establish either, an
    // unsupported method, a failing ledger, a truncated connection - says nothing about where this
    // process is: choosing a session on the strength of it would create the next question in the
    // wrong one, and a guard that took it for "outside" would let through the process it exists
    // to stop.
    match client.request(Method::QuestionReadOwn, &params).await {
        Ok(Ok(_)) => Probe::Inside,
        Ok(Err(error)) if error.code == ErrorCode::PermissionDenied => Probe::Inside,
        Ok(Err(error)) if error.code == ErrorCode::NotInKrSession => Probe::Outside,
        Ok(Err(error)) if error.code == ErrorCode::ResourceUnavailable => {
            Probe::Silent(Shown::protocol(&error))
        }
        Ok(Err(error)) => Probe::Silent(shown!("it answered {}", error.code)),
        Err(error) => Probe::Silent(Shown::ipc(&error)),
    }
}

/// Calls a read on this session's worker.
///
/// # Errors
///
/// Returns the host's refusal, or a transport failure.
pub async fn read<P, T>(client: &mut LocalClient, method: Method, params: &P) -> Result<T>
where
    P: serde::Serialize + ?Sized,
    T: kr_protocol::wire::WireMessage,
{
    let outcome = client.request(method, params).await?;
    decode(outcome.map_err(CliError::Refused)?)
}

/// Calls a mutation on this session's worker.
///
/// # Errors
///
/// Returns the host's refusal, or a transport failure.
pub async fn mutate<P, T>(
    client: &mut LocalClient,
    method: Method,
    target: ActionTarget,
    params: &P,
) -> Result<T>
where
    P: serde::Serialize + ?Sized,
    T: kr_protocol::wire::WireMessage,
{
    mutate_within(
        client,
        method,
        target,
        params,
        kr_protocol::limits::DEFAULT_MUTATION_TTL,
    )
    .await
}

/// Calls a mutation on this session's worker that asks for a lifetime of `ttl`.
///
/// # Errors
///
/// Returns the host's refusal, or a transport failure.
pub async fn mutate_within<P, T>(
    client: &mut LocalClient,
    method: Method,
    target: ActionTarget,
    params: &P,
    ttl: kr_protocol::scalars::DurationMs,
) -> Result<T>
where
    P: serde::Serialize + ?Sized,
    T: kr_protocol::wire::WireMessage,
{
    let action_id = ActionId::new(kr_ipc::new_uuid());
    let outcome = client
        .mutate_within(method, action_id, target, params, ttl)
        .await?;
    decode(outcome.map_err(CliError::Refused)?)
}

/// Calls a mutation on the daemon and tells a failure of the link by when it came.
///
/// A failure before the request is composed sent nothing and is returned as it is. From the moment
/// it is composed, the request may be on its way, and a failure to send it, to wait for the reply
/// or to read the reply says nothing of what the host did: the host may have carried the request
/// out and lost only its answer. That is the host's own "outcome unknown", returned as a refusal
/// with that code, so a command tells it as it tells an outcome the host could not confirm.
///
/// # Errors
///
/// Returns the host's refusal, a failure before the request was sent, or the unknown outcome.
pub async fn mutate_unconfirmable<P, T>(
    client: &mut LocalClient,
    method: Method,
    target: ActionTarget,
    params: &P,
) -> Result<T>
where
    P: serde::Serialize + ?Sized,
    T: kr_protocol::wire::WireMessage,
{
    let action_id = ActionId::new(kr_ipc::new_uuid());
    let mutation = client.compose(method, action_id, target, params).await?;
    let unknown = |shown: Shown| {
        CliError::Refused(kr_client::error::refusal(ErrorCode::OutcomeUnknown, shown))
    };
    let outcome = client
        .repeat(&mutation)
        .await
        .map_err(|failure| unknown(Shown::ipc(&failure)))?;
    outcome
        .map_err(CliError::Refused)?
        .to_typed()
        .map_err(|error| unknown(Shown::cbor(&error)))
}

fn decode<T: kr_protocol::wire::WireMessage>(value: ParamsValue) -> Result<T> {
    value.to_typed().map_err(|error| {
        CliError::Other(shown!(
            "the host's answer could not be read: {}",
            Shown::cbor(&error)
        ))
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use kr_protocol::ids::{EnvironmentId, SessionEpoch};
    use kr_protocol::scalars::{AuthorisationKey, TimestampMs, Uuid};

    use super::*;

    /// A descriptor that names a session and nothing a question reaches: the question is asked of
    /// the test's own closure.
    fn worker(session: u8) -> WorkerDescriptor {
        WorkerDescriptor {
            session_id: SessionId::new(Uuid::from_bytes([session; 16])),
            session_epoch: SessionEpoch::V1,
            environment_id: EnvironmentId::new(Uuid::from_bytes([0xe0; 16])),
            display_number: kr_protocol::session::DisplayNumber::new(u64::from(session)),
            boot_identity: kr_ipc::identity::boot_identity().expect("a boot identity"),
            process_start_identity: kr_ipc::identity::current_process_start_identity()
                .expect("a process identity"),
            protocol_version: kr_protocol::hello::PROTOCOL_VERSION,
            endpoint: String::new(),
            worker_public_key: AuthorisationKey::from_bytes([1; 32]),
            worker_profile: kr_protocol::identity::WorkerProfile::HeadlessUser,
            published_at_ms: TimestampMs::new(0),
        }
    }

    fn walked(sessions: &[u8]) -> Vec<Walked> {
        sessions
            .iter()
            .map(|session| Walked::Worker(worker(*session)))
            .collect()
    }

    /// How long a case waits for something that is going to happen: a bound on a hang.
    const LIVENESS: Duration = Duration::from_secs(60);

    /// Two workers that answer only once both have been asked: asked in turn, the first would wait
    /// for the second for ever, so the order of the questions is what the case shows, and no time.
    #[tokio::test]
    async fn the_workers_are_asked_together_and_not_in_turn() {
        let barrier = Arc::new(tokio::sync::Barrier::new(2));
        let answered = tokio::time::timeout(
            LIVENESS,
            ask_together(walked(&[1, 2]), move |_| {
                let barrier = Arc::clone(&barrier);
                async move {
                    barrier.wait().await;
                    Probe::Outside
                }
            }),
        )
        .await
        .expect("both workers were asked before either answered");
        assert_eq!(answered, Membership::Outside);
    }

    /// The first worker that says this process is its own ends the question, and a worker that
    /// never answers is not waited for: the control of the case above.
    #[tokio::test]
    async fn the_first_worker_that_holds_the_process_ends_the_question() {
        let answered = tokio::time::timeout(
            LIVENESS,
            ask_together(walked(&[1, 2]), |descriptor| async move {
                if descriptor.display_number.0.get() == 2 {
                    Probe::Inside
                } else {
                    std::future::pending().await
                }
            }),
        )
        .await
        .expect("the answer of the worker that holds the process ends the question");
        assert_eq!(
            answered,
            Membership::Inside(SessionId::new(Uuid::from_bytes([2; 16])))
        );
    }

    /// A worker that gives neither answer leaves the membership unknown, which the commands that
    /// end a daemon let go on, where the guard of a command that shows a secret refuses.
    #[tokio::test]
    async fn a_worker_that_cannot_say_leaves_the_membership_unknown() {
        let answered = ask_together(walked(&[1, 2]), |descriptor| async move {
            if descriptor.display_number.0.get() == 1 {
                Probe::Outside
            } else {
                Probe::Silent(Shown::said("it did not answer in time"))
            }
        })
        .await;
        assert!(matches!(answered, Membership::Unknown(_)), "{answered:?}");
    }

    /// A command that starts the checks goes on only where every worker said this process is not
    /// its own: a worker that could not say refuses it, as one that said it is does, where the
    /// command that ends a daemon lets it go on. Where the process is inside a session the person
    /// is told to run the command in another terminal. Where it is not known, that is not the
    /// remedy, since every terminal gets the same refusal until what could not say can: a worker
    /// that did not answer is waited for, and its session named; records that cannot be read are
    /// no session's, so the person is told to repair or remove what the reason names, which is true
    /// whatever the fault, where `kr doctor` does not see every one of them.
    #[test]
    fn the_checks_are_refused_unless_every_worker_said_this_process_is_outside() {
        assert!(outside_to_run_the_checks(Membership::Outside).is_ok());
        // The general words that end the way out, whether or not a profile is recorded.
        let other_terminal = "that is not a KalaReach session, such as an SSH login.";
        for (membership, said, not_said, sends_to_another_terminal) in [
            (
                Membership::Inside(SessionId::new(Uuid::from_bytes([2; 16]))),
                "this process is inside session",
                "Repair or remove",
                true,
            ),
            (
                Membership::Unknown(Shown::said("it did not answer in time")),
                "It is not known whether this terminal is inside a KalaReach session (it did not \
                 answer in time). Run the checks again when that session answers or has ended. \
                 No checks were run.",
                "Repair or remove",
                false,
            ),
            (
                Membership::Unreadable(Shown::said("a session descriptor cannot be read")),
                "It is not known whether this terminal is inside a KalaReach session (a session \
                 descriptor cannot be read). Repair or remove what the reason names, then run the \
                 checks again. No checks were run.",
                "that session",
                false,
            ),
        ] {
            let refused = outside_to_run_the_checks(membership.clone())
                .expect_err(&format!("{membership:?} refuses the command"));
            assert_eq!(refused.code(), ErrorCode::PermissionDenied, "{refused}");
            let words = refused.to_string();
            assert!(words.contains(said), "{words}");
            assert!(!words.contains(not_said), "{words}");
            assert!(words.ends_with("No checks were run."), "{words}");
            assert_eq!(
                words.contains(other_terminal),
                sends_to_another_terminal,
                "{words}"
            );
        }
    }

    /// What could not be established keeps its kind through the walk's answer, and the first of
    /// them in the walk's order is the one told: records that cannot be read are not a worker that
    /// did not say, whichever comes first.
    #[tokio::test]
    async fn records_that_cannot_be_read_and_a_worker_that_cannot_say_are_told_apart() {
        let records = || Walked::Unreadable(Shown::said("a descriptor cannot be read"));
        let silent_worker = || Walked::Worker(worker(1));
        let says_nothing = |_| async { Probe::Silent(Shown::said("it did not answer in time")) };
        let unreadable = Membership::Unreadable(Shown::said("a descriptor cannot be read"));
        assert_eq!(
            ask_together(vec![records()], says_nothing).await,
            unreadable
        );
        let silent = ask_together(vec![silent_worker()], says_nothing).await;
        assert!(matches!(silent, Membership::Unknown(_)), "{silent:?}");
        assert_eq!(
            ask_together(vec![records(), silent_worker()], says_nothing).await,
            unreadable
        );
        let silent_first = ask_together(vec![silent_worker(), records()], says_nothing).await;
        assert!(
            matches!(silent_first, Membership::Unknown(_)),
            "{silent_first:?}"
        );
    }

    /// What the walk of a host found, as the kind and reason of each item.
    fn kinds(walked: &[Walked]) -> Vec<String> {
        walked
            .iter()
            .map(|item| match item {
                Walked::Worker(descriptor) => format!("worker {}", descriptor.session_id),
                Walked::Unreadable(why) => format!("unreadable: {why}"),
            })
            .collect()
    }

    /// A worker whose process the kernel would not describe is not one that did not answer: the
    /// walk asks it nothing, so no answer from its session settles it, and the person is told as
    /// for records that cannot be read, which is what the kernel's reading is.
    #[tokio::test]
    async fn a_worker_whose_process_cannot_be_read_is_told_as_records_that_cannot_be_read() {
        let session = || worker(7);
        let id = session().session_id;
        let reason = format!("whether the worker of session {id} is running cannot be read");
        let state = ProcessState::Unknown {
            detail: "the kernel did not answer".to_owned(),
        };
        let found = by_process_state(session(), &state).expect("what could not be established");
        assert_eq!(kinds(&[found]), vec![format!("unreadable: {reason}")]);
        let never_asked = |_| async { Probe::Outside };
        let unreadable = by_process_state(session(), &state).into_iter().collect();
        assert_eq!(
            ask_together(unreadable, never_asked).await,
            Membership::Unreadable(shown!(
                "whether the worker of session {} is running cannot be read",
                id
            ))
        );
        // The control: a worker that runs is asked, and one that has ended holds nothing.
        let running = by_process_state(session(), &ProcessState::Running);
        assert_eq!(
            kinds(&running.into_iter().collect::<Vec<_>>()),
            vec![format!("worker {id}")]
        );
        assert!(by_process_state(session(), &ProcessState::Ended).is_none());
    }

    /// A host whose records cannot be read is not one with a worker that did not say: a session
    /// descriptor that cannot be read, and an environment whose sessions cannot be listed, name no
    /// session, so the walk tells them as records that cannot be read.
    #[test]
    fn the_walk_tells_records_that_cannot_be_read_as_such() {
        let root = tempfile::tempdir().expect("a folder");
        let paths =
            kr_ipc::paths::HostPaths::new(root.path().join("run"), root.path().join("state"))
                .expect("the roots");
        let environment = paths.environment(paths.open_environment_id().expect("an environment"));
        environment.create().expect("the environment's directories");
        let directory = environment.descriptors_dir();
        let file = directory.join("not-a-descriptor.kr");
        kr_ipc::paths::write_owner_only_file(&file, b"this is not a descriptor").expect("a file");
        let found = kinds(&walk_in(&paths));
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].starts_with("unreadable: the session descriptor"),
            "{found:?}"
        );

        // A descriptor directory that is not a directory leaves the environment's sessions unlisted.
        std::fs::remove_file(&file).expect("the file goes");
        std::fs::remove_dir(&directory).expect("the directory goes");
        std::fs::write(&directory, b"not a directory").expect("a file in its place");
        let found = kinds(&walk_in(&paths));
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].starts_with("unreadable: the sessions of environment"),
            "{found:?}"
        );
    }
}
