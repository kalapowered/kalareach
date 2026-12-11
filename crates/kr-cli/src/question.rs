//! `kr question`: reading and answering an agent's questions from the terminal.
//!
//! The companion app is the primary place to answer a question: it shows the verified application
//! identity, the context and the form, and it reaches every host a person is paired with. This is
//! the same surface for the machine the session is on, for when the app is not to hand.
//!
//! Two properties matter more than the shape of the output.
//!
//! * **The identity header is the host's.** Every listing leads with the executable the broker
//!   verified. The `agent_name` a caller supplied is shown beside it and labelled unverified,
//!   because a label is not an identity.
//! * **An answer names the revision it answers.** The revision the command read is the revision it
//!   submits, so an answer to a question that moved underneath it is refused rather than applied
//!   to something else.
//!
//! Questions belong to the session, so this reaches the session's worker directly, the way
//! attaching does. It therefore keeps working while the control daemon is restarting, and the
//! authority behind it is the operating-system owner the worker's socket authenticates.
//!
//! An answer the worker could not take is kept rather than lost, because section 11 keeps an
//! offline answer as a draft. When the connection ends before the answer is sent, or after it is
//! sent and before the worker says what became of it, the answer is written to this user's state
//! directory with the question and the revision the person was shown, and the person is told.
//! `kr question drafts` reads the questions again and says of each kept answer whether it can
//! still be sent, is unlisted because its session no longer lists the question while the session's
//! daemon does not record it ended, or was retired because its question ended or moved or its
//! session is gone; it sends nothing.
//! `kr question send` sends one kept answer, after reading its question once more, and nothing else
//! sends a kept answer. The rules are the client library's own ([`kr_client::answers`]); what this
//! adds is the connection they are sent over: each session's worker, found by its descriptor and
//! proved against it before anything is sent.

use kr_client::shown;
use kr_client::shown::{Said as _, Shown};
use std::collections::BTreeMap;

use kr_client::answers::{
    self, AnswerDraft, AnswerDrafts, AnswerError, AnswerFailure, Answered, Dispatch, Earlier,
    Keeper, Leave, QuestionHost, Quoting, ReadFailure, Reconciled, Retired, SendState,
};
use kr_client::error::ClientError;
use kr_ipc::client::LocalClient;
use kr_ipc::paths::HostPaths;
use kr_protocol::envelope::ActionTarget;
use kr_protocol::error::ErrorCode;
use kr_protocol::ids::{ActionId, BuildId, EnvironmentId, QuestionId, SessionId};
use kr_protocol::method::Method;
use kr_protocol::question::{
    Question, QuestionAnswer, QuestionAnswerParams, QuestionCancelParams, QuestionReadParams,
    QuestionReadResult, QuestionResolveResult, SOMETHING_ELSE_CHOICE,
};
use kr_protocol::receipt::{ActionReadParams, ActionReadResult, Receipt};
use kr_protocol::scalars::Nullable;
use kr_protocol::worker::WorkerDescriptor;

use crate::error::{CliError, Result};
use crate::helper::{Other, Unread};
use crate::output::{self, Asked, Document, Line, Request, left, right};
use crate::resolve::{KnownEnvironment, SessionSelector, environments, find, open_worker};
use crate::stdout_line;

/// The directory, in this user's state directory, the answers kept on this device are in.
pub const KEPT_ANSWERS: &str = "kept-answers";

/// Which sessions a listing covers.
#[derive(Clone, Debug)]
pub enum Scope {
    /// One named session.
    Session(SessionSelector),
    /// Every live session this host has.
    Everything,
}

/// What a listing found: the questions waiting, and the workers it did not read.
pub struct Listed {
    /// The questions, oldest first, with the session that holds each.
    pub questions: Vec<(WorkerDescriptor, Question)>,
    /// The sessions whose workers run another release than this `kr`, which it does not read.
    pub unread: Vec<Unread>,
}

/// Lists the questions waiting for a person.
///
/// A worker of another release is not read: its questions are in the shape of its own release.
///
/// # Errors
///
/// Returns an error when no host is running, or when a named session does not exist.
pub async fn list(
    paths: &HostPaths,
    scope: &Scope,
    include_resolved: bool,
    build_id: BuildId,
) -> Result<Listed> {
    let mut found = Vec::new();
    let mut unread = Vec::new();
    for descriptor in descriptors(paths, scope)? {
        let mut client = match open_worker(&descriptor, build_id.clone()).await {
            Ok(client) => client,
            // A worker that cannot be reached is reported by `kr list`, and a listing that stopped
            // at the first one would hide every question after it.
            Err(_) => continue,
        };
        if let Some(other) = Other::of(client.acknowledgement().build.as_ref()) {
            unread.push(Unread {
                display: descriptor.display_number.get(),
                other,
            });
            continue;
        }
        let result: QuestionReadResult = read(
            &mut client,
            &QuestionReadParams {
                session_id: descriptor.session_id,
                question_id: Nullable::null(),
                include_resolved,
            },
        )
        .await?;
        for question in result.questions {
            found.push((descriptor.clone(), question));
        }
    }
    found.sort_by_key(|(_, question)| question.created_at_ms.get());
    Ok(Listed {
        questions: found,
        unread,
    })
}

/// Reads one question in full.
///
/// # Errors
///
/// Returns an error when no session holds that question.
pub async fn show(
    paths: &HostPaths,
    question_id: QuestionId,
    build_id: BuildId,
) -> Result<(WorkerDescriptor, Question)> {
    locate(paths, question_id, build_id)
        .await
        .map(|(descriptor, question, _)| (descriptor, question))
}

/// How `kr question answer` or `kr question send` ended, and what the host said of the earlier
/// sends of the answer, which is named before the new result whether the call succeeded or not.
pub struct Reported {
    /// What the host said of each earlier send of the answer; empty when there were none.
    pub earlier: Earlier,
    /// The question as the host now has it, or why the call did not end in that.
    pub outcome: Result<Question>,
}

impl Reported {
    fn failed(error: CliError) -> Self {
        Self {
            earlier: Earlier::default(),
            outcome: Err(error),
        }
    }
}

/// Answers one question, or keeps the answer on this device when its worker cannot take it.
///
/// The revision this command read is the revision the answer names, so a question that moved while
/// the person was reading it is refused rather than answered as though it had not. The identifier
/// the answer goes out under is kept on this device with the answer before anything is written to
/// the worker, so a later `kr question drafts` can ask the host what became of it. When the host
/// has an earlier send of the answer, each is named before this one goes, and an uncertain one is
/// named by it.
///
/// # Errors
///
/// The outcome is [`CliError::AnswerKept`] when the answer was kept rather than sent,
/// [`CliError::Usage`] for an answer that does not fit the question's form, [`CliError::Refused`]
/// when the question has already been resolved, has expired, or has moved to a revision this
/// command did not read, [`CliError::Unfinished`] when the worker took the answer and its reply
/// cannot be read, or took an earlier send of it, and [`CliError::UpdateDeferred`] when nothing
/// could be sent because an update of this host held one of its locks for the whole wait.
/// [`CliError::AnswerKept`] is also the outcome when the host has an earlier send of an answer that
/// it has not finished with: then this answer is neither sent nor kept, and only an answer kept
/// earlier can be.
pub async fn answer(
    paths: &HostPaths,
    question_id: QuestionId,
    answer: QuestionAnswer,
    build_id: BuildId,
) -> Reported {
    let (descriptor, question, client) = match locate(paths, question_id, build_id.clone()).await {
        Ok(found) => found,
        Err(error) => return Reported::failed(error),
    };
    let drafts = match kept_answers(paths) {
        Ok(drafts) => drafts,
        Err(error) => return Reported::failed(error),
    };
    let workers = Workers::new(paths, build_id).holding(&descriptor, client);
    let keeper = Hold::new(paths);
    let attempt = answers::answer(
        &workers,
        &keeper,
        &drafts,
        crate::attach::target(&descriptor),
        &question,
        answer,
        kr_ipc::now_ms(),
        Quoting::Sending,
    )
    .await;
    let outcome = match attempt.outcome {
        // The host has an earlier send, so the answer given now was neither sent nor kept: only an
        // answer kept before it can still be.
        Ok(Answered::Waiting(action_id)) => Err(waiting(
            action_id,
            shown!(
                "this command sent no answer and kept no new answer{}",
                older_copy(question_id, &kept_copy(&drafts, question_id))
            ),
        )),
        Ok(answered) => settled(&workers, answered),
        // What the failure says of the answer is what the attempt established, not what the
        // failure's kind suggests.
        Err(error) => Err(match (workers.delivery(), error) {
            (_, AnswerError::Keeping(_)) => keeping_failure(&keeper, question_id, &drafts),
            (
                Delivery::NotSent,
                error @ (AnswerError::Store { .. }
                | AnswerError::Unreadable { .. }
                | AnswerError::NotPermitted
                | AnswerError::Changed
                | AnswerError::Full),
            ) => not_recorded(question_id, &error, &kept_copy(&drafts, question_id)),
            (Delivery::Taken, error) => taken(
                &workers,
                descriptor.session_id,
                question_id,
                error,
                &kept_copy(&drafts, question_id),
            ),
            // The question ended or moved before this answer was sent. Nothing was removed, so an
            // answer kept for it earlier is reported as the store has it.
            (_, AnswerError::Retired(reason)) => {
                ended_first(question_id, reason, &kept_copy(&drafts, question_id))
            }
            (delivery @ (Delivery::NotSent | Delivery::NotTaken | Delivery::Unknown), error) => {
                match kept_copy(&drafts, question_id) {
                    KeptCopy::Kept => still_kept_failure(&workers, question_id, error),
                    KeptCopy::None if delivery == Delivery::Unknown => {
                        unkept(&workers, question_id, error)
                    }
                    KeptCopy::None => answer_failure(error),
                    KeptCopy::Unreadable(why) => unknown_copy(&workers, question_id, error, &why),
                }
            }
        }),
    };
    Reported {
        earlier: attempt.earlier,
        outcome,
    }
}

/// What a call that went through says: the question when the worker took the answer, and otherwise
/// the failure that tells the person what became of it.
fn settled(workers: &Workers, answered: Answered) -> Result<Question> {
    match answered {
        Answered::Sent(resolved) => shown(*resolved),
        Answered::Kept(draft) => Err(kept(workers, draft.question_id, "was kept")),
        Answered::Taken(action_id) => Err(CliError::Unfinished {
            code: ErrorCode::QuestionResolved,
            message: shown!(
                "the host took an earlier send of this answer (action {}) while its reply was \
                 lost, so this command sent nothing",
                action_id
            ),
        }),
        Answered::TakenAfterRefusal { taken, refused } => Err(CliError::Unfinished {
            code: ErrorCode::QuestionResolved,
            message: shown!(
                "the host took a send of this answer (action {}); this command's own send \
                 (action {}) was refused because the question was answered",
                taken,
                refused
            ),
        }),
        Answered::Waiting(action_id) => Err(waiting(
            action_id,
            Shown::said("this command sent nothing; the answer is still kept on this device"),
        )),
        Answered::Held(quote) => Err(CliError::AnswerKept {
            code: ErrorCode::OutcomeUnknown,
            message: shown!(
                "an earlier send of this answer (action {}) ended with an outcome the host could \
                 not establish, so this command sent nothing",
                quote.action_id
            ),
        }),
    }
}

/// The failure reported when the host has an earlier send of an answer to the question and has not
/// finished with it, so nothing was sent. `then` says what became of the answer this command was
/// given.
fn waiting(action_id: ActionId, then: Shown) -> CliError {
    CliError::AnswerKept {
        code: ErrorCode::ResourceUnavailable,
        message: shown!(
            "the host has an earlier send of an answer to this question (action {}) and has not \
             finished with it, so {}",
            action_id,
            then
        ),
    }
}

/// What the store says of an answer kept earlier for the question, to follow a report that nothing
/// was sent: it is still kept, or whether it is cannot be read, and nothing when none is kept.
fn older_copy(question_id: QuestionId, copy: &KeptCopy) -> Shown {
    match copy {
        KeptCopy::Kept => shown!(
            "; an earlier answer to question {} is still kept on this device",
            question_id
        ),
        KeptCopy::None => Shown::said(""),
        KeptCopy::Unreadable(why) => shown!(
            "; whether an earlier answer to question {} is still kept on this device cannot be read ({})",
            question_id,
            *why
        ),
    }
}

/// The failure reported when the pair could not be written to, read from or replaced on this
/// device, so nothing was sent.
fn not_recorded(question_id: QuestionId, error: &AnswerError, copy: &KeptCopy) -> CliError {
    CliError::Other(shown!(
        "this command sent no answer: {}{}",
        *error,
        older_copy(question_id, copy)
    ))
}

/// The failure reported when the answer could not be recorded on this device, so nothing was sent:
/// an update that held one of its locks for the whole wait is exit 9 here as it is for every
/// command. An answer kept earlier for the question is reported as the store has it.
fn keeping_failure(keeper: &Hold<'_>, question_id: QuestionId, drafts: &AnswerDrafts) -> CliError {
    let earlier = older_copy(question_id, &kept_copy(drafts, question_id));
    match keeper.refusal() {
        Some(CliError::UpdateDeferred(_)) => CliError::UpdateDeferred(shown!(
            "this command sent no answer and kept no new answer; an update of this host is \
             switching releases and it waited {} seconds; run it again once the update has \
             finished{}",
            kr_ipc::install::WRITERS_WAIT_SECONDS,
            earlier
        )),
        Some(refused) => CliError::Other(shown!(
            "this command sent no answer and kept no new answer: {}{}",
            refused.said(),
            earlier
        )),
        None => CliError::Other(shown!(
            "this command sent no answer and kept no new answer{}",
            earlier
        )),
    }
}

/// Reads the questions of every kept answer again, and says of each whether it can still be sent.
///
/// A kept answer whose question is still pending at the revision it answers is offered and stays
/// kept. One whose session does not list its question, while the daemon's record does not say the
/// session ended, is unlisted and stays kept. Any other is retired: this sends nothing, and it is
/// no longer kept. Nothing is sent, however often this runs.
///
/// # Errors
///
/// Returns a failure when the store cannot be read, and when a session holding a kept answer's
/// question cannot be read, in which case nothing is retired.
pub async fn drafts(paths: &HostPaths, build_id: BuildId) -> Result<Vec<Reconciled>> {
    let drafts = kept_answers(paths)?;
    let workers = Workers::new(paths, build_id).knowing(&drafts.drafts().map_err(answer_failure)?);
    answers::reconcile(&workers, &drafts)
        .await
        .map_err(|error| unreconciled(&workers, error))
}

/// The failure `kr question drafts` reports when a session holding a kept answer could not be
/// read, which retires nothing.
///
/// A worker that could not be reached is named, with what its daemon said of the session, rather
/// than reported as a connection that ended.
fn unreconciled(workers: &Workers, error: AnswerError) -> CliError {
    match (error, workers.failure()) {
        (AnswerError::Host { error, .. }, Some(failure))
            if matches!(*error, ClientError::ConnectionEnded) =>
        {
            CliError::HostUnavailable(shown!("{}; no kept answer was retired", failure.why))
        }
        (error, _) => answer_failure(error),
    }
}

/// Sends one kept answer, which is the one way a kept answer is ever sent.
///
/// The question is read again first, and an answer whose question ended or moved is retired rather
/// than sent. The host is asked about every earlier send of the answer first: one it took is
/// reported and nothing is sent, and one whose outcome it could not establish is named, before
/// the new send goes and by it.
///
/// # Errors
///
/// The outcome is [`CliError::Usage`] when no answer to the question is kept,
/// [`CliError::AnswerKept`] when the worker could not take it and it stays kept,
/// [`CliError::Refused`] when the question ended or moved, and [`CliError::Unfinished`] when the
/// worker took it, or an earlier send of it, and what came after failed.
pub async fn send(paths: &HostPaths, question_id: QuestionId, build_id: BuildId) -> Reported {
    let drafts = match kept_answers(paths) {
        Ok(drafts) => drafts,
        Err(error) => return Reported::failed(error),
    };
    let (draft, basis) = match drafts.entry(question_id) {
        Ok(Some(found)) => found,
        Ok(None) => {
            return Reported::failed(CliError::Usage(shown!(
                "no answer to question {} is kept on this device",
                question_id
            )));
        }
        Err(error) => return Reported::failed(answer_failure(error)),
    };
    let workers = Workers::new(paths, build_id).knowing(std::slice::from_ref(&draft));
    let keeper = Hold::new(paths);
    let attempt = answers::send(&workers, &keeper, &drafts, &draft, &basis, Quoting::Sending).await;
    let outcome = match attempt.outcome {
        Ok(answered) => settled(&workers, answered),
        Err(AnswerError::Keeping(_)) => Err(keeping_failure(&keeper, question_id, &drafts)),
        // The library keeps a draft it could not send for any reason but its question's end, so
        // what is still in the store says whether it stayed kept. The failure is reported as
        // itself, with what the store says beside it, and a store that cannot be read replaces
        // nothing the attempt established.
        Err(error) => {
            let copy = if matches!(error, AnswerError::Retired(_)) {
                KeptCopy::None
            } else {
                kept_copy(&drafts, question_id)
            };
            Err(if workers.delivery() == Delivery::Taken {
                taken(&workers, draft.session_id, question_id, error, &copy)
            } else {
                match copy {
                    KeptCopy::Kept => still_kept_failure(&workers, question_id, error),
                    KeptCopy::None => answer_failure(error),
                    KeptCopy::Unreadable(why) => unknown_copy(&workers, question_id, error, &why),
                }
            })
        }
    };
    Reported {
        earlier: attempt.earlier,
        outcome,
    }
}

/// The failure a kept answer `kr question send` could not send is reported as.
///
/// The failure keeps its own code. What it says about the answer is what sending it established,
/// as the worker connection recorded it step by step: nothing written, refused by the worker, or
/// written with nothing to say whether the worker took it.
fn still_kept_failure(workers: &Workers, question_id: QuestionId, error: AnswerError) -> CliError {
    let retention = shown!(
        "the answer to question {} is still kept on this device",
        question_id
    );
    let delivery = workers.delivery();
    let failure = workers.failure();
    let kept = |refusal: &kr_protocol::error::ProtocolError| {
        // The refusal says this command's send was not taken. A question that ended may have been
        // ended by another send of the answer, so the answer is not also said to be one the worker
        // did not take: the next reading names the send it took.
        let standing = if matches!(
            refusal.code,
            ErrorCode::QuestionResolved | ErrorCode::QuestionExpired
        ) {
            shown!(
                "{}; `kr question drafts` says whether the worker took another send of it",
                retention
            )
        } else {
            retained(delivery, retention.clone())
        };
        kr_client::error::refusal(
            refusal.code,
            shown!("{}; {}", Shown::protocol(refusal), standing),
        )
    };
    let unplaced = |other: AnswerError| {
        let why = failure.map_or_else(|| shown!("{}", other), |failure| failure.why);
        CliError::AnswerKept {
            code: other.code(),
            message: kept_message(question_id, delivery, why, retention.clone()),
        }
    };
    match error {
        AnswerError::Host { error, known } => match *error {
            ClientError::Host(refusal) => CliError::Refused(kept(&refusal)),
            ClientError::Refused {
                error: refusal,
                action,
                ..
            } => CliError::ServiceRefused {
                error: kept(&refusal),
                action,
            },
            error => unplaced(AnswerError::Host {
                error: Box::new(error),
                known,
            }),
        },
        other => unplaced(other),
    }
}

/// The leave to write a kept answer and its record of sends, taken for a write and let go of when
/// it is done: the writers' lock this program's store holds, and a permit for each of the two
/// records. When an update holds the lock for the whole wait the leave is refused, and the refusal
/// is kept here so the exit status follows it.
struct Hold<'a> {
    paths: &'a HostPaths,
    refusal: std::sync::Mutex<Option<CliError>>,
}

impl<'a> Hold<'a> {
    fn new(paths: &'a HostPaths) -> Self {
        Self {
            paths,
            refusal: std::sync::Mutex::new(None),
        }
    }

    /// Why the leave was last refused.
    fn refusal(&self) -> Option<CliError> {
        self.refusal
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }
}

impl Keeper for Hold<'_> {
    fn keep<R>(&self, work: impl FnOnce(&Leave<'_>) -> R) -> std::result::Result<R, Shown> {
        let taken = (|| {
            let writers = crate::barrier::hold(self.paths)?;
            let answers = crate::barrier::permit(&writers, &answers::WRITTEN)?;
            let sends = crate::barrier::permit(&writers, &kr_client::sends::WRITTEN)?;
            Ok::<R, CliError>(work(&Leave { answers, sends }))
        })();
        taken.map_err(|refused| {
            let said = refused.said();
            *self
                .refusal
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(refused);
            said
        })
    }
}

/// Opens the answers kept on this device, in this user's state directory, readable only by its
/// owner.
///
/// # Errors
///
/// Returns [`CliError::Other`] when the directory cannot be created or narrowed to its owner.
pub fn kept_answers(paths: &HostPaths) -> Result<AnswerDrafts> {
    AnswerDrafts::open(paths.state_root().join(KEPT_ANSWERS)).map_err(answer_failure)
}

/// What the store on this device says of the answer kept for one question.
#[derive(Debug)]
enum KeptCopy {
    /// An answer to the question is kept.
    Kept,
    /// None is kept.
    None,
    /// The store cannot be read, so whether one is kept is not known.
    Unreadable(Shown),
}

/// Whether an answer to `question_id` is kept on this device, read without failing, so that once
/// an answer went out a store that cannot be read is reported beside what the attempt established
/// and never in place of it.
fn kept_copy(drafts: &AnswerDrafts, question_id: QuestionId) -> KeptCopy {
    match drafts.drafts() {
        Ok(kept) if kept.iter().any(|draft| draft.question_id == question_id) => KeptCopy::Kept,
        Ok(_) => KeptCopy::None,
        Err(error) => KeptCopy::Unreadable(shown!("{}", error)),
    }
}

/// The failure an answer kept rather than delivered is reported as, with why and what to do next.
fn kept(workers: &Workers, question_id: QuestionId, which: &'static str) -> CliError {
    let failure = workers.failure().unwrap_or_else(|| Failure {
        code: ErrorCode::ResourceUnavailable,
        why: Shown::said("its session's worker could not take it"),
    });
    let retention = shown!(
        "the answer to question {} {} on this device",
        question_id,
        which
    );
    CliError::AnswerKept {
        code: failure.code,
        message: kept_message(question_id, workers.delivery(), failure.why, retention),
    }
}

/// The failure reported when a worker took the answer and what came after failed: its reply could
/// not be read, or the copy kept on this device could not be removed.
///
/// The answer is never called unsent, and it is not offered for sending again: the next
/// `kr question drafts` finds from the worker's record that it took the answer and retires any copy
/// still kept.
fn taken(
    workers: &Workers,
    session_id: SessionId,
    question_id: QuestionId,
    error: AnswerError,
    copy: &KeptCopy,
) -> CliError {
    let after = workers
        .failure()
        .map_or_else(|| shown!("{}", error), |failure| failure.why);
    let copy = match copy {
        KeptCopy::Kept => shown!(
            "an answer to question {} is still kept on this device, and \
             `kr question drafts` retires it once it reads the worker's record of the answer",
            question_id
        ),
        KeptCopy::None => Shown::said("nothing is kept for it"),
        KeptCopy::Unreadable(why) => shown!(
            "whether an answer to question {} is still kept on this device cannot be read ({})",
            question_id,
            *why
        ),
    };
    CliError::Unfinished {
        code: error.code(),
        message: shown!(
            "session {}'s worker took the answer to question {}, but {}; {}",
            session_id,
            question_id,
            after,
            copy
        ),
    }
}

/// The failure `kr question send` reports for a kept answer it did not deliver when the store
/// cannot say whether the answer is still kept: what the attempt established, and that.
fn unknown_copy(
    workers: &Workers,
    question_id: QuestionId,
    error: AnswerError,
    why: &Shown,
) -> CliError {
    let retention = shown!(
        "whether the answer to question {} is still kept on this device cannot be read ({})",
        question_id,
        *why
    );
    let reason = workers
        .failure()
        .map_or_else(|| shown!("{}", error), |failure| failure.why);
    CliError::Unfinished {
        code: error.code(),
        message: shown!("{}: {}", retained(workers.delivery(), retention), reason),
    }
}

/// The failure `kr question answer` reports for a question that ended or moved before this answer
/// reached it: this answer was not sent, and an answer kept for the question earlier is reported
/// as the store has it, because nothing removed it.
fn ended_first(question_id: QuestionId, reason: Retired, copy: &KeptCopy) -> CliError {
    let what = match reason {
        Retired::Ended(state) => shown!("question {} was already {}", question_id, state),
        Retired::Moved { revision } => {
            shown!("question {} is now at revision {}", question_id, revision)
        }
        Retired::Gone => shown!("question {} is not on this host any more", question_id),
    };
    let earlier = match copy {
        KeptCopy::Kept => Shown::said(
            "; an earlier answer to it is still kept on this device, and `kr question drafts` \
             retires it",
        ),
        KeptCopy::None => Shown::said(""),
        KeptCopy::Unreadable(why) => shown!(
            "; whether an earlier answer to it is still kept on this device cannot be read ({})",
            *why
        ),
    };
    CliError::Refused(kr_client::error::refusal(
        AnswerError::Retired(reason).code(),
        shown!(
            "{}, so this command did not send this answer{}",
            what,
            earlier
        ),
    ))
}

/// The failure reported for an answer that went out, whose fate is not known, and of which no copy
/// is kept on this device, so nothing remains to ask the worker about.
fn unkept(workers: &Workers, question_id: QuestionId, error: AnswerError) -> CliError {
    let why = workers
        .failure()
        .map_or_else(|| shown!("{}", error), |failure| failure.why);
    CliError::Refused(kr_client::error::refusal(
        error.code(),
        shown!(
            "{}. The answer was not kept: `kr question show {}` says whether its question was \
             answered",
            why,
            question_id
        ),
    ))
}

/// Says what became of a kept answer, claiming no more about its delivery than was established.
///
/// An answer that may have reached its worker is never said to be unsent; the next
/// `kr question drafts` retires it when it did arrive.
fn kept_message(
    question_id: QuestionId,
    delivery: Delivery,
    why: Shown,
    retention: Shown,
) -> Shown {
    let next = match delivery {
        Delivery::NotSent | Delivery::NotTaken => shown!(
            "`kr question drafts` says whether it can still be sent, and \
             `kr question send {}` sends it",
            question_id
        ),
        Delivery::Unknown => shown!(
            "`kr question drafts` retires it if it arrived, and \
             `kr question send {}` sends it if it did not",
            question_id
        ),
        Delivery::Taken => {
            Shown::said("`kr question drafts` retires it once it reads the worker's record of it")
        }
    };
    shown!("{}: {}. {}", retained(delivery, retention), why, next)
}

/// That an answer is kept, and what this command established about its delivery.
fn retained(delivery: Delivery, retention: Shown) -> Shown {
    match delivery {
        Delivery::NotSent => shown!("{}, and this command did not send it", retention),
        Delivery::NotTaken => shown!("{}, and its session's worker did not take it", retention),
        Delivery::Unknown => shown!(
            "{}, and whether its session's worker took it is not known",
            retention
        ),
        Delivery::Taken => shown!("{}, and its session's worker took it", retention),
    }
}

/// What this command's attempt to send an answer established about whether its worker took it.
///
/// It is recorded as the attempt goes, independently of how the attempt failed, so a failure after
/// the answer went out is never read as an answer that did not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Delivery {
    /// Nothing was written to the worker.
    NotSent,
    /// The worker answered that it did not take it.
    NotTaken,
    /// It was written, and nothing says whether the worker took it.
    Unknown,
    /// The worker answered that it took it.
    Taken,
}

/// Why the last answer was not taken, or what failed after it was, as the connection to its
/// worker recorded it.
#[derive(Clone, Debug)]
struct Failure {
    code: ErrorCode,
    why: Shown,
}

/// Turns a failure of the kept-answer rules into this command's own.
fn answer_failure(error: AnswerError) -> CliError {
    let code = error.code();
    match error {
        AnswerError::Form(message) => CliError::Usage(message),
        AnswerError::Retired(reason) => CliError::Refused(kr_client::error::refusal(
            code,
            shown!(
                "{}, so this command did not send the kept answer, which is no longer kept",
                retired_because(reason)
            ),
        )),
        AnswerError::Host { error, .. } => match *error {
            ClientError::Host(refusal) => CliError::Refused(refusal),
            ClientError::Refused {
                error: refusal,
                action,
                ..
            } => CliError::ServiceRefused {
                error: refusal,
                action,
            },
            ClientError::Ipc(failure) => CliError::Refused(kr_client::error::refusal(
                failure.code(),
                Shown::ipc(&failure),
            )),
            other => CliError::HostUnavailable(shown!("{}", other)),
        },
        AnswerError::Unlisted => CliError::Refused(kr_client::error::refusal(
            code,
            Shown::said(UNLISTED_BECAUSE),
        )),
        AnswerError::Changed => {
            CliError::Refused(kr_client::error::refusal(code, shown!("{}", error)))
        }
        AnswerError::Store { .. }
        | AnswerError::Unreadable { .. }
        | AnswerError::NotPermitted
        | AnswerError::Keeping(_)
        | AnswerError::Full
        | AnswerError::Unsettled => CliError::Other(shown!("{}", error)),
    }
}

/// Why a kept answer is neither offered nor retired, in the words a person is shown.
const UNLISTED_BECAUSE: &str = "its session does not list the question now, and its daemon's \
                                record does not say the session ended";

/// Why a kept answer will not be sent, in the words a person is shown.
fn retired_because(reason: Retired) -> Shown {
    match reason {
        Retired::Ended(state) => shown!("the question was {} while the answer was kept", state),
        Retired::Moved { revision } => shown!(
            "the question moved to revision {} while the answer was kept",
            revision
        ),
        Retired::Gone => Shown::said("its session is not on this host any more"),
    }
}

/// Renders one kept answer, as `kr question drafts` found it, for a script.
#[must_use]
pub fn kept_rendered(reconciled: &Reconciled) -> Document {
    let (draft, state, reason, reason_code, action) = match reconciled {
        Reconciled::Offered { draft, .. } => (draft, "offered", None, None, None),
        Reconciled::Unlisted(draft) => (
            draft,
            "unlisted",
            Some(Shown::said(UNLISTED_BECAUSE)),
            Some(AnswerError::Unlisted.code()),
            None,
        ),
        Reconciled::Waiting { draft, action_id } => (
            draft,
            "waiting",
            Some(Shown::said(WAITING_BECAUSE)),
            None,
            Some(*action_id),
        ),
        Reconciled::Unsettled(draft) => (
            draft,
            "unsettled",
            Some(Shown::said(UNSETTLED_BECAUSE)),
            Some(AnswerError::Unsettled.code()),
            None,
        ),
        Reconciled::Taken { draft, action_id } => (
            draft,
            "taken",
            Some(Shown::said(TAKEN_BECAUSE)),
            None,
            Some(*action_id),
        ),
        Reconciled::Retired { draft, reason } => (
            draft,
            "retired",
            Some(retired_because(*reason)),
            Some(AnswerError::Retired(*reason).code()),
            None,
        ),
    };
    let earlier = match reconciled {
        Reconciled::Offered { earlier, .. } => earlier_documents(earlier),
        _ => Vec::new(),
    };
    Document::new()
        .with("question_id", output::said(&draft.question_id))
        .with("session_id", output::said(&draft.session_id))
        .with("state", state)
        .with("reason", reason)
        .with("reason_code", reason_code.map(ErrorCode::as_str))
        .with("action_id", action.map(|action| output::said(&action)))
        .with("earlier", earlier)
        .with("question_revision", draft.question_revision.get())
        .with("answer", answer_document(&draft.answer))
        .with("drafted_at_ms", draft.drafted_at_ms.get())
}

/// Renders one kept answer, as `kr question drafts` found it, as a line for a person.
#[must_use]
pub fn kept_line(reconciled: &Reconciled) -> Line {
    match reconciled {
        Reconciled::Offered { draft, earlier } => stdout_line!(
            "{}  offered  {} at revision {}; send it with kr question send {}{}",
            draft.question_id,
            answer_words(&draft.answer),
            draft.question_revision.get(),
            draft.question_id,
            earlier_words(earlier)
        ),
        Reconciled::Unlisted(draft) => stdout_line!(
            "{}  unlisted  {}; it is still kept, and this command did not send it",
            draft.question_id,
            UNLISTED_BECAUSE
        ),
        Reconciled::Waiting { draft, action_id } => stdout_line!(
            "{}  waiting  {} (action {}); it is still kept, and this command did not send it",
            draft.question_id,
            WAITING_BECAUSE,
            *action_id
        ),
        Reconciled::Unsettled(draft) => stdout_line!(
            "{}  unsettled  {}; it is still kept, and this command did not send it",
            draft.question_id,
            UNSETTLED_BECAUSE
        ),
        Reconciled::Taken { draft, action_id } => stdout_line!(
            "{}  taken  {} (action {}); this command did not send it, and it is no longer kept",
            draft.question_id,
            TAKEN_BECAUSE,
            *action_id
        ),
        Reconciled::Retired { draft, reason } => stdout_line!(
            "{}  retired  {}; this command did not send it, and it is no longer kept",
            draft.question_id,
            retired_because(*reason)
        ),
    }
}

/// Why a kept answer is waiting, in the words a person is shown.
const WAITING_BECAUSE: &str = "the host has an earlier send of it and has not finished with it";

/// Why a kept answer is unsettled, in the words a person is shown.
const UNSETTLED_BECAUSE: &str = "it is not settled: the host could not be asked what became of an \
                                 earlier send of it, or the answer changed while it was read";

/// What the host did with a kept answer that was taken, in the words a person is shown.
const TAKEN_BECAUSE: &str = "the host took an earlier send of it while its reply was lost";

/// What the host said of each earlier send, for a script.
#[must_use]
pub fn earlier_documents(earlier: &Earlier) -> Vec<Document> {
    earlier
        .sends()
        .map(|(action_id, state)| {
            let (word, code) = match state {
                SendState::Applied => ("applied", None),
                SendState::Pending => ("pending", None),
                SendState::Unknown { .. } => ("unknown", None),
                SendState::Refused(code) => ("refused", *code),
                SendState::NoRecord => ("no_record", None),
                SendState::Unreadable(ReadFailure::Failed) => ("unreadable", None),
                SendState::Unreadable(ReadFailure::Refused(code)) => ("unreadable", Some(*code)),
            };
            Document::new()
                .with("action_id", output::said(action_id))
                .with("state", word)
                .with("code", code.map(ErrorCode::as_str))
        })
        .collect()
}

/// What the host said of each earlier send worth showing, as one sentence each.
fn earlier_sentences(earlier: &Earlier) -> Vec<Shown> {
    earlier
        .sends()
        .filter_map(|(action_id, state)| match state {
            SendState::Unknown { .. } => Some(shown!(
                "an earlier send of this answer (action {}) ended with an outcome the host could \
                 not establish; sending now is a new action that names it",
                *action_id
            )),
            SendState::NoRecord => Some(shown!(
                "the host has no record of the earlier send (action {})",
                *action_id
            )),
            SendState::Refused(Some(code)) => Some(shown!(
                "the host refused the earlier send (action {}): {}",
                *action_id,
                *code
            )),
            SendState::Refused(None) => Some(shown!(
                "the host refused the earlier send (action {})",
                *action_id
            )),
            SendState::Unreadable(_) => Some(shown!(
                "the host could not be asked what became of the earlier send (action {})",
                *action_id
            )),
            SendState::Applied | SendState::Pending => None,
        })
        .collect()
}

/// What the host said of each earlier send, appended to a line for a person.
fn earlier_words(earlier: &Earlier) -> Shown {
    earlier_sentences(earlier)
        .into_iter()
        .fold(Shown::said(""), |line, sentence| {
            shown!("{}; {}", line, sentence)
        })
}

/// An answer, for a script: its text and its choice are the person's own.
fn answer_document(answer: &QuestionAnswer) -> Document {
    Document::new()
        .with("kind", answer.kind())
        .with(
            "text",
            answer
                .text()
                .map(|text| Asked::text(Request::Question, text)),
        )
        .with(
            "choice_id",
            match answer {
                QuestionAnswer::Choice { choice_id } => {
                    Some(Asked::text(Request::Question, choice_id))
                }
                _ => None,
            },
        )
        .with(
            "decided",
            match answer {
                QuestionAnswer::Decision { decided } => Some(*decided),
                _ => None,
            },
        )
}

/// An answer, in the words a person is shown: text as it was written, quoted, and a choice by its
/// identifier.
fn answer_words(answer: &QuestionAnswer) -> Asked {
    match answer {
        QuestionAnswer::Input { text } | QuestionAnswer::Other { text } => {
            Asked::text(Request::Question, &format!("{text:?}"))
        }
        QuestionAnswer::Choice { choice_id } => {
            Asked::text(Request::Question, &format!("choice {choice_id}"))
        }
        QuestionAnswer::Decision { decided } => {
            Asked::text(Request::Question, if *decided { "yes" } else { "no" })
        }
    }
}

/// This host's session workers, as the answering rules reach them.
///
/// A session's worker is found by its descriptor and proved against it before anything is sent to
/// it, as every command that reaches a worker proves it, and one connection to it is kept for the
/// length of the command. What the attempt to send an answer established is recorded step by step,
/// and why it failed beside it, so the person is told what is known of the answer and no more.
pub struct Workers {
    paths: HostPaths,
    build_id: BuildId,
    connections: tokio::sync::Mutex<BTreeMap<SessionId, LocalClient>>,
    failure: std::sync::Mutex<Option<Failure>>,
    /// What the attempt to send the answer has established so far. Nothing is written before the
    /// attempt, so it starts as not sent.
    delivery: std::sync::Mutex<Delivery>,
    /// The environment each session ran in: where its descriptor is published, and whose daemon
    /// says whether it ended.
    environments: BTreeMap<SessionId, EnvironmentId>,
}

impl Workers {
    /// Reaches this host's workers with `build_id`.
    #[must_use]
    pub fn new(paths: &HostPaths, build_id: BuildId) -> Self {
        Self {
            paths: paths.clone(),
            build_id,
            connections: tokio::sync::Mutex::new(BTreeMap::new()),
            failure: std::sync::Mutex::new(None),
            delivery: std::sync::Mutex::new(Delivery::NotSent),
            environments: BTreeMap::new(),
        }
    }

    /// Knows the environment each of these kept answers' sessions ran in.
    #[must_use]
    pub fn knowing(mut self, drafts: &[AnswerDraft]) -> Self {
        self.environments.extend(
            drafts
                .iter()
                .map(|draft| (draft.session_id, draft.target.environment_id)),
        );
        self
    }

    /// Starts from a connection already open to the worker `descriptor` names, and proved.
    #[must_use]
    pub fn holding(mut self, descriptor: &WorkerDescriptor, client: LocalClient) -> Self {
        self.environments
            .insert(descriptor.session_id, descriptor.environment_id);
        self.connections
            .get_mut()
            .insert(descriptor.session_id, client);
        self
    }

    /// Why the last answer was not taken, or what failed after it was.
    fn failure(&self) -> Option<Failure> {
        self.failure
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn failed(&self, code: ErrorCode, why: Shown) {
        *self
            .failure
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Failure { code, why });
    }

    /// What the attempt to send the answer established about whether its worker took it.
    fn delivery(&self) -> Delivery {
        *self
            .delivery
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn delivered(&self, delivery: Delivery) {
        *self
            .delivery
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = delivery;
    }

    /// The connection to the worker of `session_id`, opened and proved when there is none yet.
    async fn connection<'a>(
        &self,
        connections: &'a mut BTreeMap<SessionId, LocalClient>,
        session_id: SessionId,
    ) -> std::result::Result<&'a mut LocalClient, ClientError> {
        Ok(match connections.entry(session_id) {
            std::collections::btree_map::Entry::Occupied(held) => held.into_mut(),
            std::collections::btree_map::Entry::Vacant(missing) => {
                missing.insert(self.open(session_id).await?)
            }
        })
    }

    /// Opens and proves a connection to the worker of `session_id`.
    ///
    /// A session ends only when its environment's daemon says so: a closure its registry keeps, or
    /// no record at all of a session whose descriptor is proved absent. That, and nothing else, is
    /// the host's own `UNKNOWN_SESSION`, which retires a kept answer as gone. On their own, a
    /// descriptor that is missing, a descriptor or directory that cannot be read or trusted, and a
    /// worker that cannot be reached say nothing about whether the session ended, and retire
    /// nothing.
    async fn open(&self, session_id: SessionId) -> std::result::Result<LocalClient, ClientError> {
        let gone = |why: Shown| ClientError::refusal(ErrorCode::UnknownSession, why);
        let Some(descriptor) = self.descriptor(session_id)? else {
            return Err(match self.record(session_id, false).await {
                Ok(Record::Ended(why)) => gone(why),
                Ok(Record::NotEnded(why)) | Err(why) => ClientError::refusal(
                    ErrorCode::ResourceUnavailable,
                    shown!(
                        "session {} has published no descriptor, and {}",
                        session_id,
                        why
                    ),
                ),
            });
        };
        match open_worker(&descriptor, self.build_id.clone()).await {
            // A worker of another release is not read: its questions are in the shape of its own
            // release, so nothing is decided about a kept answer from it, and none is retired.
            Ok(client) => match Other::of(client.acknowledgement().build.as_ref()) {
                None => Ok(client),
                Some(other) => Err(ClientError::refusal(
                    ErrorCode::UnsupportedSchema,
                    Unread {
                        display: descriptor.display_number.get(),
                        other,
                    }
                    .said("question"),
                )),
            },
            // A worker that cannot be reached may have ended with its session; only a closure
            // its daemon keeps says so.
            Err(error) => match self.record(session_id, true).await {
                Ok(Record::Ended(why)) => Err(gone(why)),
                Ok(Record::NotEnded(why)) | Err(why) => {
                    self.failed(
                        ErrorCode::ResourceUnavailable,
                        shown!(
                            "session {}'s worker could not be reached ({}), and {}",
                            session_id,
                            error,
                            why
                        ),
                    );
                    Err(ClientError::ConnectionEnded)
                }
            },
        }
    }

    /// The descriptor `session_id` published in the environment it ran in, or none when that
    /// environment's descriptor directory, read and trusted, holds none for it.
    ///
    /// Only that one environment is read, and by the session's own name, so an answer of none is
    /// the directory's own word that nothing is published there, never a directory that could not
    /// be read.
    ///
    /// # Errors
    ///
    /// An environment this host cannot identify, and a descriptor directory or file that cannot be
    /// read or trusted, are failures: they are no evidence the session is gone, and they are not a
    /// worker to reach.
    fn descriptor(
        &self,
        session_id: SessionId,
    ) -> std::result::Result<Option<WorkerDescriptor>, ClientError> {
        let unreadable =
            |detail: Shown| ClientError::refusal(ErrorCode::ResourceUnavailable, detail);
        let environment = self.environment(session_id).map_err(|why| {
            unreadable(shown!(
                "session {}'s descriptor cannot be looked for: {}",
                session_id,
                why
            ))
        })?;
        kr_ipc::descriptor::read(&environment.paths, session_id).map_err(|error| {
            unreadable(shown!(
                "whether session {} has published a descriptor cannot be read: {}",
                session_id,
                Shown::ipc(&error)
            ))
        })
    }

    /// The environment `session_id` ran in, as this host knows it.
    fn environment(&self, session_id: SessionId) -> std::result::Result<KnownEnvironment, Shown> {
        let Some(environment_id) = self.environments.get(&session_id) else {
            return Err(Shown::said("which environment it ran in is not known"));
        };
        crate::resolve::select(&self.paths, Some(&environment_id.to_string()))
            .map_err(|error| shown!("{}", error))
    }

    /// What the daemon of the environment `session_id` ran in says of whether it ended.
    ///
    /// A closure its registry keeps says it did, and so, for a session whose descriptor is proved
    /// absent (`published` false), does a registry that never held it: nothing on this host can
    /// reach such a session again. A session the daemon reports live, or has no record of while its
    /// descriptor is published, has not ended as far as the record goes.
    ///
    /// # Errors
    ///
    /// A daemon that cannot be asked, and an environment this host does not have, establish
    /// nothing; the error says why.
    async fn record(
        &self,
        session_id: SessionId,
        published: bool,
    ) -> std::result::Result<Record, Shown> {
        let Some(environment) = self.environments.get(&session_id) else {
            return Err(Shown::said("which environment it ran in is not known"));
        };
        let environment = environment.to_string();
        match crate::resolve::registered(
            &self.paths,
            &SessionSelector::Identifier(session_id),
            Some(&environment),
        )
        .await
        {
            Ok(crate::resolve::Registered::Closed { .. }) => {
                Ok(Record::Ended(shown!("session {} has closed", session_id)))
            }
            Err(CliError::UnknownSession(_)) if !published => Ok(Record::Ended(shown!(
                "this host has no record of session {}",
                session_id
            ))),
            Err(CliError::UnknownSession(_)) => Ok(Record::NotEnded(Shown::said(
                "its environment's daemon has no record of it",
            ))),
            Ok(crate::resolve::Registered::Unpublished { state, .. }) => Ok(Record::NotEnded(
                shown!("its environment's daemon reports it {}", state),
            )),
            Err(error) => Err(shown!(
                "whether it has ended cannot be established: {}",
                error
            )),
        }
    }
}

/// What the daemon of a session's environment says of whether the session ended.
enum Record {
    /// It ended, and how that is known.
    Ended(Shown),
    /// It has not, as far as the record goes, and what the record says.
    NotEnded(Shown),
}

/// Whether a failure of the connection to a worker is the connection going, rather than something
/// the worker sent or said.
///
/// The drafts library keeps an answer on exactly these and on a transient refusal, and shows every
/// other failure: a malformed message is the worker's own answer, not a lost connection.
fn connection_went(failure: &kr_ipc::IpcError) -> bool {
    matches!(
        failure,
        kr_ipc::IpcError::PeerClosed
            | kr_ipc::IpcError::Socket { .. }
            | kr_ipc::IpcError::TruncatedFrame { .. }
            | kr_ipc::IpcError::Frame(kr_protocol::frame::FrameError::Incomplete { .. })
    )
}

impl QuestionHost for Workers {
    async fn questions(
        &self,
        session_id: SessionId,
    ) -> std::result::Result<Vec<Question>, ClientError> {
        let mut connections = self.connections.lock().await;
        let client = self.connection(&mut connections, session_id).await?;
        let outcome = client
            .request(
                Method::QuestionRead,
                &QuestionReadParams {
                    session_id,
                    question_id: Nullable::null(),
                    include_resolved: true,
                },
            )
            .await;
        let value = match outcome {
            Ok(Ok(value)) => value,
            Ok(Err(refusal)) => return Err(ClientError::from(refusal)),
            Err(error) => {
                connections.remove(&session_id);
                return Err(ClientError::Ipc(error));
            }
        };
        let read: QuestionReadResult = value.to_typed()?;
        Ok(read.questions)
    }

    async fn answer(
        &self,
        target: ActionTarget,
        params: QuestionAnswerParams,
        dispatch: Dispatch,
    ) -> std::result::Result<QuestionResolveResult, AnswerFailure> {
        let session_id = params.session_id;
        // Nothing is written until the mutation goes out, and nothing an earlier read or attempt
        // recorded is this answer's.
        self.delivered(Delivery::NotSent);
        *self
            .failure
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        let mut connections = self.connections.lock().await;
        let client = self
            .connection(&mut connections, session_id)
            .await
            .map_err(AnswerFailure::unwritten)?;
        // Nothing is sent to a worker whose reply this build cannot be sure to read.
        check_worker(client.acknowledgement().build.as_ref(), session_id)
            .map_err(|refusal| AnswerFailure::unwritten(ClientError::Host(refusal)))?;
        let action_id = dispatch.action_id;
        let expected = answers::supersession(dispatch.quote).map_err(AnswerFailure::unwritten)?;
        // Composing reads whatever the worker already sent and writes nothing, so a failure here
        // sent nothing.
        let mut mutation = match client
            .compose(Method::QuestionAnswer, action_id, target, &params)
            .await
        {
            Ok(mutation) => mutation,
            Err(failure) => {
                connections.remove(&session_id);
                self.failed(
                    failure.code(),
                    shown!(
                        "the connection to session {}'s worker failed before the answer was sent \
                         ({})",
                        session_id,
                        Shown::ipc(&failure)
                    ),
                );
                return Err(AnswerFailure::unwritten(ClientError::Ipc(failure)));
            }
        };
        // A send that follows an uncertain one names it, and shows the worker that it was read.
        mutation.expected = expected;
        // From here the answer may be on its way, and only the worker's word says more.
        self.delivered(Delivery::Unknown);
        match client.repeat(&mutation).await {
            Ok(Ok(value)) => {
                self.delivered(Delivery::Taken);
                match value.to_typed::<QuestionResolveResult>() {
                    Ok(resolved) => Ok(resolved),
                    Err(unreadable) => {
                        let error = ClientError::from(unreadable);
                        self.failed(error.code(), shown!("its reply cannot be read ({})", error));
                        Err(AnswerFailure::from(error))
                    }
                }
            }
            // A refusal is the worker not taking the answer, unless the worker itself says it
            // cannot tell what became of it.
            Ok(Err(refusal)) => {
                if refusal.code == ErrorCode::OutcomeUnknown {
                    self.failed(
                        refusal.code,
                        shown!(
                            "session {}'s worker could not say what became of it ({}: {})",
                            session_id,
                            refusal.code,
                            Shown::protocol(&refusal)
                        ),
                    );
                } else {
                    self.delivered(Delivery::NotTaken);
                    self.failed(
                        refusal.code,
                        shown!(
                            "session {}'s worker refused it ({}: {})",
                            session_id,
                            refusal.code,
                            Shown::protocol(&refusal)
                        ),
                    );
                }
                Err(AnswerFailure::from(ClientError::from(refusal)))
            }
            // Sending reads what is pending, writes the answer and waits for the reply, and a
            // connection that goes at any of those points may have carried the answer or not.
            Err(failure) if connection_went(&failure) => {
                connections.remove(&session_id);
                self.failed(
                    ErrorCode::OutcomeUnknown,
                    shown!(
                        "the connection to session {}'s worker ended while the answer was being \
                         sent ({})",
                        session_id,
                        Shown::ipc(&failure)
                    ),
                );
                Err(AnswerFailure::from(ClientError::SubmissionUncertain {
                    action_id,
                }))
            }
            // A reply this command cannot read came after the answer went out, so the answer may
            // have been taken.
            Err(failure) => {
                connections.remove(&session_id);
                self.failed(
                    failure.code(),
                    shown!(
                        "session {}'s worker sent a reply this command cannot read, so whether it \
                         took the answer is not known ({})",
                        session_id,
                        Shown::ipc(&failure)
                    ),
                );
                Err(AnswerFailure::from(ClientError::Ipc(failure)))
            }
        }
    }

    async fn receipt(
        &self,
        session_id: SessionId,
        action_id: ActionId,
    ) -> std::result::Result<Receipt, ClientError> {
        let mut connections = self.connections.lock().await;
        let client = self.connection(&mut connections, session_id).await?;
        let outcome = client
            .request(
                Method::ActionRead,
                &ActionReadParams {
                    action_id,
                    session_id: Some(session_id),
                },
            )
            .await;
        let value = match outcome {
            Ok(Ok(value)) => value,
            Ok(Err(refusal)) => return Err(ClientError::from(refusal)),
            Err(error) => {
                connections.remove(&session_id);
                return Err(ClientError::Ipc(error));
            }
        };
        let read: ActionReadResult = value.to_typed()?;
        Ok(read.receipt)
    }

    /// Says what the host said of the earlier sends, before the new one goes.
    fn learned(&self, earlier: &Earlier) {
        for sentence in earlier_sentences(earlier) {
            crate::report::say(&sentence);
        }
    }

    /// Whether the daemon of the environment the session ran in says it ended, with its descriptor
    /// read as `open` reads it, so a session is gone here exactly when it is gone there.
    async fn session_ended(&self, session_id: SessionId) -> std::result::Result<bool, ClientError> {
        let published = self.descriptor(session_id)?.is_some();
        match self.record(session_id, published).await {
            Ok(Record::Ended(_)) => Ok(true),
            Ok(Record::NotEnded(_)) => Ok(false),
            Err(why) => Err(ClientError::refusal(
                ErrorCode::ResourceUnavailable,
                shown!(
                    "session {} does not list the question, and {}",
                    session_id,
                    why
                ),
            )),
        }
    }
}

/// What `kr question cancel` says when its cancellation ended with an outcome nobody established:
/// the session whose worker keeps the receipt, and the question the later request names. Where the
/// host holds no receipt for the earlier action, the plain command asks again.
fn cancel_unknown(session: Shown, question_id: QuestionId) -> crate::unknown::Unknown {
    let command = shown!("kr question cancel {}", question_id);
    crate::unknown::Unknown {
        what: "the cancellation",
        read_back: crate::unknown::ReadBack::of(session, None),
        later: Some(crate::unknown::Later {
            asks_again: shown!("`{}` asks again", command),
            command,
        }),
    }
}

/// Cancels one question.
///
/// The cancellation is sent once. When its outcome is not established, the command ends as
/// [`crate::unknown::Unknown::ended`] says and sends nothing more. A later cancellation is made only
/// by `after_unknown`, the person's own request that names the earlier action: the command reads
/// that action's receipt from the worker, shows it, refuses unless it is a cancellation of unknown
/// outcome, and sends a new action that names it and the revision shown.
///
/// # Errors
///
/// As [`answer`], and a usage failure when `after_unknown` does not name a cancellation whose
/// outcome the worker could not establish.
pub async fn cancel(
    paths: &HostPaths,
    question_id: QuestionId,
    after_unknown: Option<ActionId>,
    build_id: BuildId,
) -> Result<Question> {
    let (descriptor, question, mut client) = locate(paths, question_id, build_id).await?;
    check_worker(
        client.acknowledgement().build.as_ref(),
        descriptor.session_id,
    )
    .map_err(CliError::Refused)?;
    let unknown = cancel_unknown(shown!("{}", descriptor.session_id), question_id);
    let quote = match after_unknown {
        Some(earlier) => Some(
            crate::unknown::earlier(
                &mut client,
                earlier,
                Method::QuestionCancel,
                "cancellation",
                &unknown,
            )
            .await?,
        ),
        None => None,
    };
    let result: QuestionResolveResult = crate::unknown::mutate_naming(
        &mut client,
        Method::QuestionCancel,
        crate::attach::target(&descriptor),
        &QuestionCancelParams {
            session_id: descriptor.session_id,
            question_id,
            expected_revision: question.revision,
        },
        quote,
        &unknown,
    )
    .await?;
    shown(result)
}

/// The question a resolution shows, which the host shows this command whole: it answers as the
/// owner at this machine, whose authority has no grant to narrow it.
///
/// # Errors
///
/// Returns [`CliError::Unfinished`] when the host took the action and left the question out of its
/// answer, which it does for a caller whose authority does not reach it.
fn shown(resolved: QuestionResolveResult) -> Result<Question> {
    let (session_id, question_id) = (resolved.session_id, resolved.question_id);
    resolved.into_question().ok_or_else(|| CliError::Unfinished {
        code: ErrorCode::PermissionDenied,
        message: shown!(
            "session {}'s worker took the action on question {}, and does not show the question \
             to this command",
            session_id,
            question_id
        ),
    })
}

/// Refuses a worker whose frames this build cannot be sure to read, before an answer or a
/// cancellation goes to it.
///
/// A worker outlives an upgrade, and what it answers an answer or a cancellation with changes from
/// one protocol version to the next: a worker of an earlier build keeps the whole question in its
/// reply and a later one may hold it back, so a command that sent the action and then could not
/// read the reply would leave its person unsure whether it was taken. A worker states its build in
/// its answer to the hello, and one whose protocol version shares this build's compatibility level
/// reads and writes the same frames. Nothing is sent to any other.
fn check_worker(
    stated: Option<&kr_protocol::local::LocalBuild>,
    session_id: SessionId,
) -> std::result::Result<(), kr_protocol::error::ProtocolError> {
    use kr_protocol::hello::PACKAGE_VERSION;

    let said = |version: kr_protocol::hello::PackageVersion| {
        shown!("{}.{}.{}", version.major, version.minor, version.patch)
    };
    let worker = match stated {
        Some(build) if build.protocol_version.shares_frames_with(PACKAGE_VERSION) => {
            return Ok(());
        }
        Some(build) => shown!(
            "runs on {} with protocol {}",
            crate::shown::build_name(&build.build_id),
            said(build.protocol_version)
        ),
        None => {
            Shown::said("runs on a worker of an earlier build, which states no protocol version")
        }
    };
    Err(kr_client::error::refusal(
        ErrorCode::UnsupportedSchema,
        shown!(
            "session {} {}, and this is {} with protocol {}: this kr cannot be sure to read what \
             that worker answers an answer or a cancellation with, so nothing was sent. Use a kr of \
             the worker's build",
            session_id,
            worker,
            crate::shown::build_name(&crate::build_id()),
            said(PACKAGE_VERSION)
        ),
    ))
}

/// Renders one question for a script. Its text, its context, its choices, its label, the
/// executable that asked it and its answer are what an agent and its person wrote, shown to the
/// person who asked for the question.
#[must_use]
pub fn rendered(descriptor: &WorkerDescriptor, question: &Question) -> Document {
    Document::new()
        .with("question_id", output::said(&question.question_id))
        .with("revision", question.revision.get())
        .with("state", question.state.as_str())
        .with("session_id", output::said(&question.session_id))
        .with("display_number", descriptor.display_number.get())
        .with("type", question.kind.as_str())
        .with("context", Asked::text(Request::Question, &question.context))
        .with(
            "question",
            Asked::text(Request::Question, &question.question),
        )
        .with(
            "choices",
            question
                .choices
                .iter()
                .map(|choice| {
                    Document::new()
                        .with(
                            "choice_id",
                            Asked::text(Request::Question, &choice.choice_id),
                        )
                        .with("label", Asked::text(Request::Question, &choice.label))
                })
                .collect::<Vec<_>>(),
        )
        // The identity the broker verified, and the label the caller supplied, kept apart.
        .with(
            "verified_source",
            Document::new()
                .with(
                    "executable",
                    question
                        .source
                        .executable
                        .as_ref()
                        .map(|executable| Asked::text(Request::Question, executable)),
                )
                .with("pid", question.source.process.pid.get())
                .with(
                    "application_instance_id",
                    output::said(&question.source.application_instance_id),
                )
                .with("session_member", question.source.session_member)
                .with("ancestry", question.source.ancestry)
                .with("launch_channel", question.source.launch_channel),
        )
        .with(
            "unverified_agent_label",
            question
                .source
                .agent_label
                .as_ref()
                .map(|label| Asked::text(Request::Question, label)),
        )
        .with("created_at_ms", question.created_at_ms.get())
        .with("expires_at_ms", question.expires_at_ms.get())
        .with(
            "answer",
            question.answer.as_ref().map(|record| {
                answer_document(&record.answer)
                    .with(
                        "actor_id",
                        Asked::text(Request::Question, &record.actor_id.to_string()),
                    )
                    .with(
                        "device_id",
                        record.device_id.as_ref().map(|device| output::said(device)),
                    )
                    .with("question_revision", record.question_revision.get())
                    .with("answered_at_ms", record.answered_at_ms.get())
            }),
        )
}

/// Renders one question as a line for a person.
#[must_use]
pub fn line(descriptor: &WorkerDescriptor, question: &Question) -> Line {
    let text = Asked::text(Request::Question, &first_line(&question.question));
    let pid = question.source.process.pid.get();
    match question.source.executable.as_ref() {
        Some(executable) => stdout_line!(
            "{} {}  {} {} {}  [{} ({})]",
            left(36, &question.question_id),
            right(4, &descriptor.display_number.get()),
            left(9, &question.state.as_str()),
            left(8, &question.kind.as_str()),
            text,
            Asked::text(Request::Question, executable),
            pid
        ),
        None => stdout_line!(
            "{} {}  {} {} {}  [process {}]",
            left(36, &question.question_id),
            right(4, &descriptor.display_number.get()),
            left(9, &question.state.as_str()),
            left(8, &question.kind.as_str()),
            text,
            pid
        ),
    }
}

/// Renders one question in full, for a person about to answer it.
#[must_use]
pub fn detail(descriptor: &WorkerDescriptor, question: &Question) -> Vec<Line> {
    let asked = |text: &str| Asked::text(Request::Question, text);
    let pid = question.source.process.pid.get();
    let mut lines = vec![
        stdout_line!("question  {}", question.question_id),
        stdout_line!(
            "session   {} (display {})",
            question.session_id,
            descriptor.display_number.get()
        ),
        match question.source.executable.as_ref() {
            Some(executable) => stdout_line!(
                "asked by  {} ({})  (verified)",
                Asked::text(Request::Question, executable),
                pid
            ),
            None => stdout_line!("asked by  process {}  (verified)", pid),
        },
    ];
    if let Some(label) = question.source.agent_label.as_ref() {
        lines.push(stdout_line!(
            "label     {}  (unverified, supplied by the caller)",
            asked(label)
        ));
    }
    lines.push(stdout_line!(
        "state     {} at revision {}",
        question.state.as_str(),
        question.revision.get()
    ));
    lines.push(stdout_line!("expires   {}", question.expires_at_ms.get()));
    lines.push(stdout_line!(""));
    if !question.context.trim().is_empty() {
        lines.push(stdout_line!("{}", asked(&question.context)));
        lines.push(stdout_line!(""));
    }
    lines.push(stdout_line!("{}", asked(&question.question)));
    if !question.choices.is_empty() {
        lines.push(stdout_line!(""));
        for choice in &question.choices {
            let note = if choice.choice_id == SOMETHING_ELSE_CHOICE {
                "   (--other \"...\")"
            } else {
                ""
            };
            lines.push(stdout_line!(
                "  {} {}{}",
                left(20, &asked(&choice.choice_id)),
                asked(&choice.label),
                note
            ));
        }
    }
    if let Some(record) = question.answer.as_ref() {
        let answered = match &record.answer {
            QuestionAnswer::Input { text } | QuestionAnswer::Other { text } => asked(text),
            QuestionAnswer::Choice { choice_id } => asked(choice_id),
            QuestionAnswer::Decision { decided } => asked(if *decided { "yes" } else { "no" }),
        };
        lines.push(stdout_line!(""));
        lines.push(stdout_line!(
            "answered  {} by {}",
            answered,
            asked(&record.actor_id.to_string())
        ));
    }
    lines
}

fn first_line(text: &str) -> String {
    let line = text.lines().next().unwrap_or_default();
    if line.chars().count() > 48 {
        let shortened: String = line.chars().take(47).collect();
        format!("{shortened}…")
    } else {
        line.to_owned()
    }
}

/// Finds the session holding one question, and the connection to it.
///
/// A worker of another release is not asked: the level it states is read from its hello, before
/// any question, so no answer of one is read in this build's shape. When no worker this `kr` reads
/// holds the question and some were not read, the failure names them and the command that reads
/// them.
///
/// The question is read by name, which always fits a frame. A worker that does not hold it refuses
/// that read, and so does one that will not show its questions, and the refusal cannot tell them
/// apart; the worker's pending questions can, because a worker that will not show its questions
/// refuses that read too. The pending questions are not the whole history, which a long-lived
/// session grows past what one frame holds, but they can pass it as well: such a worker could not
/// be asked, and is reported as one.
async fn locate(
    paths: &HostPaths,
    question_id: QuestionId,
    build_id: BuildId,
) -> Result<(WorkerDescriptor, Question, LocalClient)> {
    let mut unread = Vec::new();
    // The first worker that could not say whether it holds the question, with its display number
    // when its descriptor was read. A question that no worker lists is unknown only if every
    // worker was asked: one that could not be asked may hold it.
    let mut unasked: Option<(Option<u64>, CliError)> = None;
    let (found, unreadable) = every_descriptor(paths)?;
    if let Some(error) = unreadable {
        unasked.get_or_insert((None, error));
    }
    for descriptor in found {
        let display = descriptor.display_number.get();
        let mut client = match open_worker(&descriptor, build_id.clone()).await {
            Ok(client) => client,
            Err(error) => {
                unasked.get_or_insert((Some(display), error));
                continue;
            }
        };
        if let Some(other) = Other::of(client.acknowledgement().build.as_ref()) {
            unread.push(Unread { display, other });
            continue;
        }
        match holds(&mut client, &descriptor, question_id).await {
            Ok(Some(question)) => return Ok((descriptor, question, client)),
            Ok(None) => {}
            Err(error) => {
                unasked.get_or_insert((Some(display), error));
            }
        }
    }
    if unread.is_empty() {
        if let Some((_, error)) = unasked {
            return Err(error);
        }
        return Err(CliError::Usage(shown!(
            "no session on this host has question {}",
            question_id
        )));
    }
    let notes = unread.iter().map(|worker| worker.said("question"));
    // A worker that could not be asked is named beside the ones another release runs, so that the
    // person is not told the question is in the latter alone.
    let unasked = unasked.map(|(display, error)| {
        let why = match &error {
            CliError::Refused(refusal) => Shown::protocol(refusal),
            other => other.said(),
        };
        match display {
            Some(display) => shown!(". Session {} could not be asked either: {}", display, why),
            None => shown!(". A session could not be asked either: {}", why),
        }
    });
    Err(CliError::Refused(kr_client::error::refusal(
        ErrorCode::UnsupportedSchema,
        shown!(
            "no session this kr reads has question {}, and nothing was sent. {}{}",
            question_id,
            Shown::joined(notes, " "),
            unasked.unwrap_or_else(|| Shown::said(""))
        ),
    )))
}

/// Asks one worker for one question: the question when it holds it, none when it was asked and
/// does not, and the failure when it could not be asked.
async fn holds(
    client: &mut LocalClient,
    descriptor: &WorkerDescriptor,
    question_id: QuestionId,
) -> Result<Option<Question>> {
    let named: Result<QuestionReadResult> = read(
        client,
        &QuestionReadParams {
            session_id: descriptor.session_id,
            question_id: Nullable::some(question_id),
            include_resolved: true,
        },
    )
    .await;
    match named {
        Ok(result) => Ok(result
            .questions
            .into_iter()
            .find(|question| question.question_id == question_id)),
        // A worker that does not hold the question refuses the read of it as permission denied.
        // So does one that will not show its questions, as one does whose membership lease ended,
        // so what the refusal means is read from its pending questions.
        Err(CliError::Refused(refusal)) if refusal.code == ErrorCode::PermissionDenied => {
            let pending: QuestionReadResult = read(
                client,
                &QuestionReadParams {
                    session_id: descriptor.session_id,
                    question_id: Nullable::null(),
                    include_resolved: false,
                },
            )
            .await?;
            Ok(pending
                .questions
                .into_iter()
                .find(|question| question.question_id == question_id))
        }
        Err(error) => Err(error),
    }
}

fn descriptors(paths: &HostPaths, scope: &Scope) -> Result<Vec<WorkerDescriptor>> {
    match scope {
        Scope::Session(selector) => {
            let (_, descriptor) = find(paths, selector, None)?;
            Ok(vec![descriptor])
        }
        Scope::Everything => Ok(every_descriptor(paths)?.0),
    }
}

/// The descriptor of every session of every environment, in display order, and the first failure
/// to read one: a directory that cannot be listed, or a file that is not a descriptor. A session
/// whose descriptor cannot be read is one that cannot be asked, which a search for one question
/// has to know, since the question may be there.
fn every_descriptor(paths: &HostPaths) -> Result<(Vec<WorkerDescriptor>, Option<CliError>)> {
    let mut found = Vec::new();
    let mut unreadable = None;
    for known in environments(paths)? {
        collect(&known, &mut found, &mut unreadable);
    }
    found.sort_by_key(|descriptor| descriptor.display_number.get());
    Ok((found, unreadable))
}

fn collect(
    known: &KnownEnvironment,
    found: &mut Vec<WorkerDescriptor>,
    unreadable: &mut Option<CliError>,
) {
    let entries = match kr_ipc::descriptor::read_all(&known.paths) {
        Ok(entries) => entries,
        Err(error) => {
            unreadable.get_or_insert(CliError::HostUnavailable(shown!(
                "the sessions of environment {} cannot be listed: {}",
                known.environment_id,
                Shown::ipc(&error)
            )));
            return;
        }
    };
    for entry in entries {
        match entry.descriptor {
            Ok(descriptor) => found.push(descriptor),
            // The reason is the descriptor reader's own text about a file it found, and is not
            // repeated: which file, and that it could not be read, is what is established.
            Err(_) => {
                unreadable.get_or_insert(CliError::HostUnavailable(shown!(
                    "the session descriptor {} cannot be read",
                    Shown::stored(&entry.path, &[], &["kr"])
                )));
            }
        }
    }
}

async fn read<T: kr_protocol::wire::WireMessage>(
    client: &mut LocalClient,
    params: &QuestionReadParams,
) -> Result<T> {
    let outcome = client.request(Method::QuestionRead, params).await?;
    outcome
        .map_err(CliError::Refused)?
        .to_typed()
        .map_err(|error| {
            CliError::Other(shown!(
                "the host's answer could not be read: {}",
                Shown::cbor(&error)
            ))
        })
}

#[cfg(test)]
mod tests {
    use kr_protocol::identity::{ProcessStartIdentity, ProcessStartSource};
    use kr_protocol::ids::{ApplicationInstanceId, ConnectionId, QuestionRevision, SessionEpoch};
    use kr_protocol::question::{QuestionKind, QuestionSource, QuestionState};
    use kr_protocol::scalars::{TimestampMs, Uuid};

    use super::*;

    /// KR-REQ-26.10: an answer that was not sent is kept only where the release `current` names reads
    /// kept answers at the format this build writes them in, or does not read them. Where it lists
    /// another format, nothing is kept; whatever it lists, an earlier answer of a later format is not
    /// replaced. A refusal because an update holds the writers'
    /// lock keeps its exit status 9, and says the answer was neither sent nor kept.
    #[cfg(unix)]
    #[test]
    fn an_answer_is_recorded_only_where_the_current_release_allows_and_the_exit_follows_the_refusal()
     {
        use crate::barrier::testing::Listing;

        let directory = tempfile::tempdir().expect("a directory");
        let drafts = AnswerDrafts::open(directory.path().join("answers")).expect("a store");
        let draft = AnswerDraft {
            version: answers::ANSWER_FORMAT,
            target: crate::attach::target(&descriptor()),
            session_id: descriptor().session_id,
            question_id: question(QuestionState::Pending).question_id,
            question_revision: QuestionRevision::new(1),
            answer: QuestionAnswer::Decision { decided: true },
            drafted_at_ms: TimestampMs::new(5),
        };
        let kept = directory
            .path()
            .join("answers")
            .join(format!("{}.answer", draft.question_id));
        let record = |writers: kr_ipc::install::Writers| -> Result<()> {
            let leave = Leave {
                answers: crate::barrier::permit(&writers, &answers::WRITTEN)?,
                sends: crate::barrier::permit(&writers, &kr_client::sends::WRITTEN)?,
            };
            let basis = drafts.basis(draft.question_id).map_err(answer_failure)?;
            drafts
                .begin(
                    &draft,
                    &basis,
                    &[],
                    ActionId::new(kr_ipc::new_uuid()),
                    &leave,
                )
                .map(|_| ())
                .map_err(answer_failure)
        };

        let elsewhere = Listing::of(&[(answers::WRITTEN.store, answers::WRITTEN.version + 1)]);
        assert!(record(elsewhere.writers).is_err());
        assert!(
            !kept.exists(),
            "nothing is kept in a format the release does not list"
        );
        let sends_elsewhere = Listing::of(&[
            (answers::WRITTEN.store, answers::WRITTEN.version),
            (
                kr_client::sends::WRITTEN.store,
                kr_client::sends::WRITTEN.version + 1,
            ),
        ]);
        assert!(record(sends_elsewhere.writers).is_err());
        assert!(
            !kept.exists(),
            "nothing is kept beside a record of sends in a format the release does not list"
        );

        for (what, listing) in [
            (
                "the format it lists",
                Listing::of(&[(answers::WRITTEN.store, answers::WRITTEN.version)]),
            ),
            ("no kept answers", Listing::of(&[("registry", 7)])),
        ] {
            record(listing.writers)
                .unwrap_or_else(|error| panic!("kept where the release lists {what}: {error}"));
            assert_eq!(drafts.drafts().expect("reads"), vec![draft.clone()]);
        }

        // An earlier answer of a later format, a valid record that only the format member says is
        // later, stays whatever the release lists.
        let later = kr_cbor::to_canonical_vec(&AnswerDraft {
            version: answers::ANSWER_FORMAT + 1,
            ..draft.clone()
        })
        .expect("a record of a later format");
        std::fs::write(&kept, &later).expect("planted");
        for listing in [
            Listing::of(&[(answers::WRITTEN.store, answers::WRITTEN.version)]),
            Listing::of(&[("registry", 7)]),
        ] {
            assert!(record(listing.writers).is_err());
            assert_eq!(std::fs::read(&kept).expect("reads"), later);
        }

        // The exit status follows the refusal, and the report says nothing was sent.
        let paths = kr_ipc::testing::TempHost::create();
        let keeper = Hold::new(paths.paths());
        *keeper.refusal.lock().expect("the lock") =
            Some(CliError::UpdateDeferred(Shown::said("an update waits")));
        let reported = keeping_failure(&keeper, draft.question_id, &drafts);
        assert_eq!(reported.exit_code(), 9, "{reported}");
        assert!(
            reported
                .said()
                .as_str()
                .contains("sent no answer and kept no new answer"),
            "it says nothing was sent or kept: {reported}"
        );
        *keeper.refusal.lock().expect("the lock") =
            Some(CliError::Other(Shown::said("the lock could not be used")));
        let other = keeping_failure(&keeper, draft.question_id, &drafts);
        assert_eq!(other.exit_code(), 1);
    }

    fn descriptor() -> WorkerDescriptor {
        WorkerDescriptor {
            session_id: SessionId::new(Uuid::from_bytes([1; 16])),
            session_epoch: SessionEpoch::V1,
            environment_id: kr_protocol::ids::EnvironmentId::new(Uuid::from_bytes([2; 16])),
            display_number: kr_protocol::session::DisplayNumber::new(3),
            boot_identity: kr_protocol::identity::BootIdentity {
                source: kr_protocol::identity::BootIdentitySource::LinuxBootId,
                value: kr_protocol::scalars::Bytes::new(b"boot".to_vec()),
            },
            process_start_identity: ProcessStartIdentity::new(
                9,
                ProcessStartSource::LinuxProcStat,
                1,
            ),
            endpoint: "/tmp/socket".to_owned(),
            worker_public_key: kr_protocol::scalars::AuthorisationKey::from_bytes([0; 32]),
            worker_profile: kr_protocol::identity::WorkerProfile::HeadlessUser,
            protocol_version: kr_protocol::hello::PROTOCOL_VERSION,
            published_at_ms: TimestampMs::new(1),
        }
    }

    fn question(state: QuestionState) -> Question {
        Question {
            question_id: QuestionId::new(Uuid::from_bytes([4; 16])),
            revision: QuestionRevision::new(1),
            state,
            session_id: SessionId::new(Uuid::from_bytes([1; 16])),
            session_epoch: SessionEpoch::V1,
            kind: QuestionKind::Select,
            context: "two ways".to_owned(),
            question: "which one?".to_owned(),
            choices: vec![
                kr_protocol::question::QuestionChoice {
                    choice_id: "left".to_owned(),
                    label: "Left".to_owned(),
                },
                kr_protocol::question::QuestionChoice::something_else(),
            ],
            source: QuestionSource {
                application_instance_id: ApplicationInstanceId::new(Uuid::from_bytes([5; 16])),
                process: ProcessStartIdentity::new(42, ProcessStartSource::LinuxProcStat, 7),
                executable: Nullable::some("/usr/bin/some-agent".to_owned()),
                agent_label: Nullable::some("Totally The Host".to_owned()),
                connection_id: ConnectionId::new(Uuid::from_bytes([6; 16])),
                launch_channel: false,
                session_member: true,
                ancestry: true,
                agent_binding_revision: Nullable::null(),
            },
            created_at_ms: TimestampMs::new(10),
            expires_at_ms: TimestampMs::new(20),
            answer: Nullable::null(),
            resolved_at_ms: Nullable::null(),
        }
    }

    #[test]
    fn the_verified_identity_leads_and_the_caller_label_is_marked_unverified() {
        let question = question(QuestionState::Pending);
        let text = detail(&descriptor(), &question)
            .iter()
            .map(|line| line.text().to_owned())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains("/usr/bin/some-agent (42)  (verified)"),
            "{text}"
        );
        assert!(text.contains("Totally The Host  (unverified, supplied by the caller)"));
        let value = rendered(&descriptor(), &question).json();
        assert_eq!(
            value["verified_source"]["executable"],
            "/usr/bin/some-agent"
        );
        assert_eq!(value["unverified_agent_label"], "Totally The Host");
    }

    #[test]
    fn the_free_text_option_is_shown_with_the_flag_that_answers_it() {
        let text = detail(&descriptor(), &question(QuestionState::Pending))
            .iter()
            .map(|line| line.text().to_owned())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("something_else"));
        assert!(text.contains("--other"));
    }

    fn kept_draft_for(question: &Question) -> AnswerDraft {
        AnswerDraft {
            version: kr_client::answers::ANSWER_FORMAT,
            target: crate::attach::target(&descriptor()),
            session_id: question.session_id,
            question_id: question.question_id,
            question_revision: question.revision,
            answer: QuestionAnswer::Choice {
                choice_id: "left".to_owned(),
            },
            drafted_at_ms: TimestampMs::new(30),
        }
    }

    #[test]
    fn a_kept_answer_says_whether_it_can_be_sent_and_why_not() {
        let draft = kept_draft_for(&question(QuestionState::Pending));
        let offered = Reconciled::Offered {
            draft: draft.clone(),
            earlier: Earlier::default(),
        };
        assert!(
            kept_line(&offered)
                .text()
                .contains("offered  choice left at revision 1")
        );
        assert_eq!(kept_rendered(&offered).json()["state"], "offered");
        assert!(kept_rendered(&offered).json()["reason"].is_null());
        for (reason, words, code) in [
            (
                Retired::Ended(QuestionState::Expired),
                "the question was expired while the answer was kept",
                "QUESTION_EXPIRED",
            ),
            (
                Retired::Ended(QuestionState::Answered),
                "the question was answered while the answer was kept",
                "QUESTION_RESOLVED",
            ),
            (
                Retired::Moved {
                    revision: QuestionRevision::new(3),
                },
                "the question moved to revision 3 while the answer was kept",
                "STALE_SESSION",
            ),
            (
                Retired::Gone,
                "its session is not on this host any more",
                "UNKNOWN_SESSION",
            ),
        ] {
            let retired = Reconciled::Retired {
                draft: draft.clone(),
                reason,
            };
            let line = kept_line(&retired).text().to_owned();
            assert!(line.contains("retired"), "{line}");
            assert!(line.contains(words), "{line}");
            assert!(line.contains("this command did not send it"), "{line}");
            assert!(!line.contains("was not sent"), "{line}");
            let document = kept_rendered(&retired).json();
            assert_eq!(document["state"], "retired");
            assert_eq!(document["reason_code"], code, "{document}");
            let refused = answer_failure(AnswerError::Retired(reason));
            assert_eq!(refused.code().as_str(), code);
            assert!(
                refused
                    .to_string()
                    .contains("this command did not send the kept answer"),
                "{refused}"
            );
            assert!(!refused.to_string().contains("was not sent"), "{refused}");
        }
    }

    /// KR-REQ-23.25: text planted in every leaf of a question that can hold free text reaches its
    /// document and its lines only as content the person asked for: what the agent asked, its
    /// context, choices and label, the executable that asked it, and the answer.
    #[test]
    fn planted_text_in_a_question_shows_only_where_it_was_asked_for() {
        use crate::output::planted::{only_asked, only_asked_lines, planted};

        let mut shown = std::collections::BTreeSet::new();
        for question in planted::<Question>() {
            shown.extend(only_asked(
                "kr question show",
                &rendered(&descriptor(), &question),
            ));
            let mut lines = detail(&descriptor(), &question);
            lines.push(line(&descriptor(), &question));
            only_asked_lines("kr question show", &lines);
        }
        for asked in [
            "question",
            "context",
            "choices[].choice_id",
            "choices[].label",
            "verified_source.executable",
            "unverified_agent_label",
            "answer.text",
        ] {
            assert!(shown.contains(asked), "{asked} shows what was asked for");
        }
    }

    #[test]
    fn a_listing_line_carries_the_state_and_the_verified_identity() {
        let line = line(&descriptor(), &question(QuestionState::Pending));
        let text = line.text();
        assert!(text.contains("pending"));
        assert!(text.contains("/usr/bin/some-agent"));
    }

    /// A cancellation that ended with an unknown outcome says what the host holds of it, what a later
    /// cancellation that names it is, and that the plain command asks again where the host holds no
    /// receipt. It does not say that a second cancellation does no harm: a second one is refused by
    /// the worker as `QUESTION_RESOLVED` when the first was applied, which changes nothing, and no
    /// requirement says that a repeat returns the existing state as one does for a close.
    #[test]
    fn a_cancellation_that_ended_unknown_says_what_each_state_of_the_host_calls_for() {
        let action = ActionId::new(Uuid::from_bytes([7; 16]));
        let question = QuestionId::new(Uuid::from_bytes([11; 16]));
        let CliError::Unfinished { message, .. } =
            cancel_unknown(shown!("5"), question).ended(action, crate::unknown::Cause::Connection)
        else {
            panic!("an unknown outcome ends as unfinished");
        };
        assert_eq!(
            message.as_str(),
            format!(
                "the exchange with the host failed after the request for the cancellation was \
                 composed, and the request may have reached the host, so whether it performed it \
                 is not known. The request was made as action {action} and is not sent again; \
                 `kr action read {action} --session 5` shows what the host holds of it. If the host \
                 holds it with an unknown outcome, `kr question cancel {question} --after-unknown \
                 {action}` makes the later request that names it. If the host holds no receipt for \
                 it, `kr question cancel {question}` asks again."
            )
        );
    }

    /// The worker's refusal to show an action it holds no receipt for is shown in the worker's words
    /// and one sentence, for a later cancellation, that says what holds if the host holds none: no
    /// action line from the code stands before it, and the `--json` message is the one it had.
    #[test]
    fn a_refused_read_of_the_earlier_cancellation_says_that_the_plain_command_asks_again() {
        let action = ActionId::new(Uuid::from_bytes([7; 16]));
        let question = QuestionId::new(Uuid::from_bytes([11; 16]));
        let worker = kr_client::error::refusal(
            ErrorCode::InvalidArgument,
            shown!("no receipt for action {}", action),
        );
        let ended = crate::unknown::read_refused(
            worker.clone(),
            action,
            "cancellation",
            &cancel_unknown(shown!("5"), question),
        );
        assert_eq!(
            ended.said().as_str(),
            format!(
                "no receipt for action {action}\nIf the host holds no receipt for action {action}, \
                 there is nothing for a later cancellation to name: `kr question cancel \
                 {question}` asks again."
            )
        );
        assert_eq!(
            ended.machine_message().as_str(),
            format!("INVALID_ARGUMENT: no receipt for action {action}")
        );
        assert_eq!(
            ended.machine_message().as_str(),
            CliError::Refused(worker).machine_message().as_str()
        );
    }
}
