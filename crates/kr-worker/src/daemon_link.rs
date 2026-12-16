//! The worker's questions to the control daemon on its rendezvous endpoint.
//!
//! The rendezvous endpoint is owner-only, and the daemon answers a running worker on it only when
//! the kernel names the process asking as the one it recorded for the session. A question is one
//! exchange on a connection of its own: the hello, the question, the answer. Nothing here keeps a
//! connection, so a daemon that restarts is asked again the next time and no state is lost with it.
//!
//! # A draft
//!
//! The daemon owns the drafts. A worker whose agent is to be offered an attachment reads what the
//! draft holds, claims the one binding it is about to offer, and reports what became of the offer
//! ([`Drafts`]). The report is the part that has to arrive: the daemon may be down when the agent
//! answers, so reports wait in a queue with a task of its own that asks again until the daemon
//! records or refuses for good. A worker that dies first is a closed session, which the daemon
//! fails every unreported offer of, so the queue needs no storage of its own.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use kr_ipc::endpoint::Connection;
use kr_ipc::framed::split;
use kr_ipc::paths::Endpoint;
use kr_protocol::envelope::ControlFrame;
use kr_protocol::error::{ErrorCode, ProtocolError, RetryCategory};
use kr_protocol::frame::StreamKind;
use kr_protocol::hello::{PROTOCOL_VERSION, ReceiveLimits};
use kr_protocol::ids::{ActorId, DraftId, SessionId};
use kr_protocol::insertion::{
    DraftAnswer, DraftFacts, DraftStep, DraftWanted, InsertionBegin, InsertionClaim,
    InsertionReport, PasteBegin, PasteReport, PasteReported, PasteSettlement, ReportedOutcome,
};
use kr_protocol::local::{LocalClientKind, LocalHello, LocalHelloAck};
use kr_protocol::scalars::CanonicalSet;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};

/// How many reports may wait for the daemon at once.
///
/// A place is reserved before an offer is claimed and travels with the claim to its report, so a
/// report is never refused for room and never waits for any. A worker with none left refuses the
/// action that would claim.
pub const MAX_PENDING_REPORTS: usize = 256;

/// How long the reporter waits before it asks again, the first time; each failure doubles it.
const FIRST_RETRY: Duration = Duration::from_millis(250);

/// The longest the reporter waits between two attempts.
const LONGEST_RETRY: Duration = Duration::from_secs(10);

/// How long one report is given to be recorded.
const REPORT_DEADLINE: Duration = Duration::from_secs(30);

/// One exchange on the control daemon's rendezvous endpoint: the hello, `request`, and the answer.
///
/// # Errors
///
/// Returns why, in words for a person, when the daemon could not be reached, did not acknowledge
/// the hello or did not answer inside `within`.
pub async fn exchange(
    rendezvous: &Path,
    request: ControlFrame,
    within: Duration,
) -> Result<ControlFrame, String> {
    exchange_checked(rendezvous, request, within, |_| true)
        .await?
        .ok_or_else(|| "the control daemon's acknowledgement was not accepted".to_owned())
}

/// One exchange as [`exchange`] makes it, except that `proceed` reads the daemon's acknowledgement
/// of the hello before the request is sent: when it says no, the request is not sent and the answer
/// is `None`.
async fn exchange_checked(
    rendezvous: &Path,
    request: ControlFrame,
    within: Duration,
    proceed: impl FnOnce(&LocalHelloAck) -> bool,
) -> Result<Option<ControlFrame>, String> {
    let exchange = async {
        let endpoint = Endpoint::from_path(rendezvous).map_err(|error| error.to_string())?;
        let connection = Connection::connect(&endpoint)
            .await
            .map_err(|error| error.to_string())?;
        let (mut reader, mut writer) = split(connection, StreamKind::Control);
        // A queue retry opens a new link. Never reuse a previous acknowledgement.
        let paste = matches!(&request, ControlFrame::DraftWanted(wanted)
            if matches!(&wanted.step, DraftStep::PasteBegin(_) | DraftStep::PasteReport(_)));
        let mut capabilities = CanonicalSet::new();
        if paste {
            capabilities.insert(
                kr_protocol::ids::CapabilityId::new(
                    kr_protocol::paste::PASTE_SETTLEMENT_CAPABILITY,
                )
                .expect("a fixed capability name"),
            );
        }
        writer
            .write_message(&ControlFrame::Hello(LocalHello {
                offered_versions: vec![PROTOCOL_VERSION],
                build_id: crate::build_id(),
                client: LocalClientKind::Worker,
                capabilities,
                max_receive: ReceiveLimits::default(),
                origin: None,
            }))
            .await
            .map_err(|error| error.to_string())?;
        let acknowledged: ControlFrame = reader
            .read_message()
            .await
            .map_err(|error| error.to_string())?;
        let ControlFrame::HelloAck(acknowledgement) = acknowledged else {
            return Err("the control daemon did not acknowledge the request".to_owned());
        };
        if !proceed(&acknowledgement)
            || (paste
                && (acknowledgement.role != kr_protocol::local::LocalRole::Rendezvous
                    || !kr_protocol::paste::supports_paste_settlement(
                        &acknowledgement.capabilities,
                    )))
        {
            return Ok(None);
        }
        writer
            .write_message(&request)
            .await
            .map_err(|error| error.to_string())?;
        reader
            .read_message::<ControlFrame>()
            .await
            .map(Some)
            .map_err(|error| error.to_string())
    };
    match tokio::time::timeout(within, exchange).await {
        Ok(answer) => answer,
        Err(_elapsed) => Err(format!(
            "the control daemon did not answer within {} seconds",
            within.as_secs()
        )),
    }
}

/// Where the control daemon is, and which session this worker serves.
#[derive(Clone, Debug)]
pub struct DaemonLink {
    session_id: SessionId,
    rendezvous: PathBuf,
}

impl DaemonLink {
    /// A link for the worker of `session_id`, reaching the daemon on `rendezvous`.
    #[must_use]
    pub const fn new(session_id: SessionId, rendezvous: PathBuf) -> Self {
        Self {
            session_id,
            rendezvous,
        }
    }

    /// The session this worker serves.
    #[must_use]
    pub const fn session_id(&self) -> SessionId {
        self.session_id
    }

    /// Asks the daemon one question about a draft, for `actor`.
    ///
    /// # Errors
    ///
    /// Returns [`Asked::Unreached`] when the daemon could not be asked, and [`Asked::Refused`] with
    /// the error it gave, whose retry category says whether asking again can help.
    pub async fn ask(
        &self,
        actor: &ActorId,
        step: DraftStep,
        within: Duration,
    ) -> Result<DraftAnswer, Asked> {
        self.ask_checked(actor, step, within, |_| true)
            .await?
            .ok_or_else(|| {
                Asked::Unreached("the control daemon's acknowledgement was not accepted".to_owned())
            })
    }

    /// Asks as [`Self::ask`] does, except that the question is sent only when `proceed` accepts the
    /// daemon's acknowledgement of the hello, which is where its build is stated. The answer is
    /// `None` when it did not: nothing was sent.
    async fn ask_checked(
        &self,
        actor: &ActorId,
        step: DraftStep,
        within: Duration,
        proceed: impl FnOnce(&LocalHelloAck) -> bool,
    ) -> Result<Option<DraftAnswer>, Asked> {
        let wanted = ControlFrame::DraftWanted(Box::new(DraftWanted {
            session_id: self.session_id,
            actor_id: actor.clone(),
            step,
        }));
        match exchange_checked(&self.rendezvous, wanted, within, proceed).await {
            Ok(None) => Ok(None),
            Ok(Some(ControlFrame::DraftAnswer(answer))) => match *answer {
                DraftAnswer::Refused(error) => Err(Asked::Refused(error)),
                answer => Ok(Some(answer)),
            },
            Ok(Some(_)) => Err(Asked::Unreached(
                "the control daemon answered with something else".to_owned(),
            )),
            Err(why) => Err(Asked::Unreached(why)),
        }
    }
}

/// The release a build identifier names: what follows the program's name.
fn release_of(build_id: &kr_protocol::ids::BuildId) -> &str {
    let text = build_id.as_str();
    text.split_once('/').map_or(text, |(_, release)| release)
}

/// Whether the daemon that acknowledged a hello is of this worker's release. A daemon that states
/// no build is one from before the statement existed, and is asked: it closes an exchange whose
/// step it does not know, and that is its answer.
fn of_this_release(acknowledgement: &LocalHelloAck) -> bool {
    acknowledgement
        .build
        .as_ref()
        .is_none_or(|build| release_of(&build.build_id) == release_of(&crate::build_id()))
}

/// Why a question about a draft was not answered.
#[derive(Debug)]
pub enum Asked {
    /// The daemon could not be reached, or did not answer.
    Unreached(String),
    /// The daemon answered that it will not.
    Refused(ProtocolError),
}

impl Asked {
    /// Whether asking again can help: the daemon was not reached, it said the condition passes, or
    /// it could not say what became of the question.
    #[must_use]
    pub fn can_be_asked_again(&self) -> bool {
        self.is_unanswered()
            || matches!(self, Self::Refused(error) if error.retry == RetryCategory::Transient)
    }

    /// Whether the daemon may have acted on the question without saying so: it was not reached or
    /// did not answer, or it answered that it could not report what became of the question.
    #[must_use]
    pub fn is_unanswered(&self) -> bool {
        match self {
            Self::Unreached(_) => true,
            Self::Refused(error) => error.retry == RetryCategory::OutcomeUnknown,
        }
    }

    /// A withheld paste result is final. A lost reply or a temporary refusal still needs a report.
    fn retry_paste_report(&self) -> bool {
        match self {
            Self::Unreached(_) => true,
            Self::Refused(error) => error.retry == RetryCategory::Transient,
        }
    }

    /// The failure as the broker states it to a caller.
    #[must_use]
    pub fn into_error(self) -> crate::broker::BrokerError {
        use crate::broker::BrokerError;
        match self {
            Self::Unreached(why) => BrokerError::ResourceUnavailable {
                detail: format!("the control daemon could not be asked about the draft: {why}"),
            },
            Self::Refused(error) => match error.code {
                // What cannot be said is asked again, and a person is told the daemon could not be
                // asked, not that the request was wrong.
                ErrorCode::ResourceUnavailable
                | ErrorCode::StorageUnavailable
                | ErrorCode::OutcomeUnknown => BrokerError::ResourceUnavailable {
                    detail: error.message,
                },
                ErrorCode::DraftConflict | ErrorCode::SessionClosed | ErrorCode::StaleSession => {
                    BrokerError::PreconditionFailed {
                        detail: error.message,
                    }
                }
                ErrorCode::PermissionDenied => BrokerError::denied(error.message),
                ErrorCode::UnsupportedCapability => BrokerError::UnsupportedCapability {
                    detail: error.message,
                },
                _ => BrokerError::InvalidArgument(error.message),
            },
        }
    }
}

/// What the worker keeps to ask the daemon about drafts.
#[derive(Debug)]
pub struct Drafts {
    link: Arc<Mutex<Option<Arc<DaemonLink>>>>,
    reporter: Reporter,
}

impl Drafts {
    pub(crate) fn new() -> Self {
        let link = Arc::new(Mutex::new(None));
        Self {
            reporter: Reporter::new(Arc::clone(&link)),
            link,
        }
    }

    /// Gives this worker the daemon to ask. Without one, an action that acts on a draft is
    /// refused.
    pub fn connect(&self, link: DaemonLink) {
        *self.link.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(link));
    }

    /// The daemon this worker asks, where it has one.
    #[must_use]
    pub fn link(&self) -> Option<Arc<DaemonLink>> {
        self.link
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Reserves the place for the report of an offer that is about to be claimed.
    ///
    /// # Errors
    ///
    /// Returns `None` when [`MAX_PENDING_REPORTS`] reports are already waiting for the daemon.
    #[must_use]
    pub fn reserve(&self) -> Option<ReportSlot> {
        Arc::clone(&self.reporter.slots)
            .try_acquire_owned()
            .ok()
            .map(|permit| ReportSlot {
                permit,
                queue: self.reporter.queue.clone(),
                waiting: Arc::clone(&self.reporter.waiting),
            })
    }

    /// Reads what a draft holds, without its text.
    ///
    /// # Errors
    ///
    /// Returns the broker's statement of why the daemon did not answer.
    pub async fn facts(
        &self,
        actor: &ActorId,
        draft_id: DraftId,
        within: Duration,
    ) -> crate::broker::Result<DraftFacts> {
        let link = self.link().ok_or_else(no_daemon)?;
        match link
            .ask(actor, DraftStep::Facts { draft_id }, within)
            .await
            .map_err(Asked::into_error)?
        {
            DraftAnswer::Facts(facts) => Ok(facts),
            _ => Err(wrong_answer()),
        }
    }

    /// Claims one binding for an offer, and holds the claim.
    ///
    /// The place `slot` reserved is the claim's: the report of the offer takes it. A daemon that
    /// refuses the claim made none, and the place is given back. A daemon that was asked and did
    /// not answer may still commit the claim, until the deadline the request carried, so a report
    /// that the offer failed is queued to be made once that deadline has passed (a binding the
    /// daemon marked `inserting` for this action then settles, and one it did not mark refuses the
    /// report, which ends it).
    ///
    /// # Errors
    ///
    /// Returns the broker's statement of why the daemon did not claim.
    pub async fn begin(
        &self,
        actor: &ActorId,
        slot: ReportSlot,
        begin: InsertionBegin,
        within: Duration,
    ) -> crate::broker::Result<(ClaimHold, InsertionClaim)> {
        let link = self.link().ok_or_else(no_daemon)?;
        match link
            .ask(actor, DraftStep::Begin(begin.clone()), within)
            .await
        {
            Ok(DraftAnswer::Claim(claim)) => {
                self.ensure_reporter();
                Ok((ClaimHold::new(slot, actor.clone(), begin), *claim))
            }
            Ok(_) => Err(wrong_answer()),
            Err(asked) if !asked.is_unanswered() => Err(asked.into_error()),
            Err(asked) => {
                self.ensure_reporter();
                let not_before = begin.deadline_boot_ms.get();
                ClaimHold::new(slot, actor.clone(), begin).report_after(
                    not_before,
                    ReportedOutcome::Failed {
                        detail: "the control daemon did not say whether the attachment was \
                                 claimed for the offer"
                            .to_owned(),
                    },
                );
                Err(asked.into_error())
            }
        }
    }
}

fn no_daemon() -> crate::broker::BrokerError {
    crate::broker::BrokerError::UnsupportedCapability {
        detail: "this worker has no control daemon to read drafts from".to_owned(),
    }
}

fn wrong_answer() -> crate::broker::BrokerError {
    crate::broker::BrokerError::ResourceUnavailable {
        detail: "the control daemon answered with something else than was asked".to_owned(),
    }
}

/// A report waiting for the daemon.
#[derive(Debug)]
struct Waiting {
    actor: ActorId,
    report: QueuedReport,
    /// The boot-clock millisecond before which the report is not made, when the claim it settles
    /// may still be committed by a daemon that was asked and did not answer.
    not_before_boot_ms: Option<u64>,
    /// The place the report holds in the queue, given back when it is recorded or refused for good.
    _slot: OwnedSemaphorePermit,
}

/// What a queued report says: what became of an offer, or of a paste.
#[derive(Clone, Debug)]
enum QueuedReport {
    Offer(InsertionReport),
    Paste(PasteReport),
}

impl QueuedReport {
    fn retry(&self, error: &Asked) -> bool {
        match self {
            Self::Offer(_) => error.can_be_asked_again(),
            Self::Paste(_) => error.retry_paste_report(),
        }
    }

    /// The question that makes the report.
    fn step(&self) -> DraftStep {
        match self {
            Self::Offer(report) => DraftStep::Report(report.clone()),
            Self::Paste(report) => DraftStep::PasteReport(report.clone()),
        }
    }
}

/// Queues `report` in the place `slot` reserved, for the task that delivers.
fn enqueue(
    slot: ReportSlot,
    actor: ActorId,
    report: QueuedReport,
    not_before_boot_ms: Option<u64>,
) {
    slot.waiting
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let waiting = Waiting {
        actor,
        report,
        not_before_boot_ms,
        _slot: slot.permit,
    };
    if slot.queue.send(waiting).is_err() {
        slot.waiting
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// The queue of reports and the task that delivers them.
#[derive(Debug)]
struct Reporter {
    slots: Arc<Semaphore>,
    queue: mpsc::UnboundedSender<Waiting>,
    /// The receiving end, until the task that delivers takes it.
    receiver: Arc<Mutex<Option<mpsc::UnboundedReceiver<Waiting>>>>,
    link: Arc<Mutex<Option<Arc<DaemonLink>>>>,
    /// How many reports have not been recorded or refused for good.
    waiting: Arc<std::sync::atomic::AtomicUsize>,
}

impl Reporter {
    fn new(link: Arc<Mutex<Option<Arc<DaemonLink>>>>) -> Self {
        let (queue, receiver) = mpsc::unbounded_channel();
        Self {
            slots: Arc::new(Semaphore::new(MAX_PENDING_REPORTS)),
            queue,
            receiver: Arc::new(Mutex::new(Some(receiver))),
            link,
            waiting: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }
    }
}

/// The place for one report, reserved before the offer it is for is claimed.
#[derive(Debug)]
pub struct ReportSlot {
    permit: OwnedSemaphorePermit,
    queue: mpsc::UnboundedSender<Waiting>,
    waiting: Arc<std::sync::atomic::AtomicUsize>,
}

/// Where an offer stands from the moment it is claimed, and so what its report says if nothing else
/// does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Standing {
    /// Claimed, and nothing has been sent to the agent: a report says the offer failed.
    Claimed,
    /// The dispatch marker is written, so the agent may have been sent the offer: a report with no
    /// outcome says it is unknown.
    Dispatched,
    /// Reported.
    Reported,
}

/// An offer the daemon has claimed for this worker, until its report is queued.
///
/// The hold owns the place its report will take. Whatever ends the action, the report is made: the
/// outcome the action came to if it came to one, and otherwise (the hold dropped, which is a bug
/// or a task that was cancelled) a report of what is known, so a binding the daemon marked
/// `inserting` does not stay so until the session ends.
#[derive(Debug)]
pub struct ClaimHold {
    slot: Option<ReportSlot>,
    actor: ActorId,
    begin: InsertionBegin,
    standing: Standing,
}

impl ClaimHold {
    pub(crate) fn new(slot: ReportSlot, actor: ActorId, begin: InsertionBegin) -> Self {
        Self {
            slot: Some(slot),
            actor,
            begin,
            standing: Standing::Claimed,
        }
    }

    /// The dispatch marker is written: from here the agent may have been sent the offer.
    pub fn dispatched(&mut self) {
        self.standing = Standing::Dispatched;
    }

    /// Reports `outcome` and ends the hold.
    pub fn report(mut self, outcome: ReportedOutcome) {
        self.send(None, outcome);
    }

    /// Reports `outcome` once the boot clock has reached `not_before_boot_ms`, and ends the hold.
    fn report_after(mut self, not_before_boot_ms: u64, outcome: ReportedOutcome) {
        self.send(Some(not_before_boot_ms), outcome);
    }

    fn send(&mut self, not_before_boot_ms: Option<u64>, outcome: ReportedOutcome) {
        let Some(slot) = self.slot.take() else {
            return;
        };
        self.standing = Standing::Reported;
        let report = InsertionReport {
            action_id: self.begin.action_id,
            draft_id: self.begin.draft_id,
            transfer_id: self.begin.transfer_id,
            attempt: self.begin.attempt,
            outcome,
        };
        enqueue(
            slot,
            self.actor.clone(),
            QueuedReport::Offer(report),
            not_before_boot_ms,
        );
    }
}

impl Drop for ClaimHold {
    fn drop(&mut self) {
        match self.standing {
            Standing::Reported => {}
            Standing::Claimed => self.send(
                None,
                ReportedOutcome::Failed {
                    detail: "the action ended before anything was sent to the agent".to_owned(),
                },
            ),
            Standing::Dispatched => self.send(
                None,
                ReportedOutcome::Unknown {
                    detail: "the action ended after the agent may have been sent the attachment, \
                             with no answer from it"
                        .to_owned(),
                },
            ),
        }
    }
}

/// A binding the daemon has claimed for a paste, until its report is made or queued.
///
/// The hold owns the place its report will take. Whatever ends the action, the report is made: what
/// the action came to if it came to anything, and otherwise (the hold dropped, which is a bug, a
/// task that was cancelled or a stop) a report of what is known. Dropped before the dispatch it
/// says the paste was restored, because nothing was written; dropped after the dispatch and before
/// the writer's word it says unknown, because the terminal may have taken the path.
#[derive(Debug)]
pub struct PasteHold {
    slot: Option<ReportSlot>,
    actor: ActorId,
    begin: PasteBegin,
    standing: Standing,
}

impl PasteHold {
    fn new(slot: ReportSlot, actor: ActorId, begin: PasteBegin) -> Self {
        Self {
            slot: Some(slot),
            actor,
            begin,
            standing: Standing::Claimed,
        }
    }

    /// The dispatch marker is written: from here the terminal may be sent the path.
    pub fn dispatched(&mut self) {
        self.standing = Standing::Dispatched;
    }

    /// The write was refused inside the boundary, and the refusal proves that nothing was written:
    /// the paste is reported as refused, and the hold ends.
    pub fn refused(mut self) {
        self.queue(None, PasteSettlement::Refused);
    }

    /// The report that says `settlement`.
    fn report_of(&self, settlement: PasteSettlement) -> PasteReport {
        PasteReport {
            action_id: self.begin.action_id,
            draft_id: self.begin.draft_id,
            transfer_id: self.begin.transfer_id,
            shown_revision: self.begin.shown_revision,
            binding_occurrence: self.begin.binding_occurrence,
            attempt: self.begin.attempt,
            payload_digest: self.begin.payload_digest,
            product: self.begin.product,
            group: self.begin.group,
            outcome: settlement,
        }
    }

    /// Queues the report of `settlement` for once the boot clock has reached `not_before_boot_ms`,
    /// and ends the hold.
    fn report_after(mut self, not_before_boot_ms: u64, settlement: PasteSettlement) {
        self.queue(Some(not_before_boot_ms), settlement);
    }

    fn queue(&mut self, not_before_boot_ms: Option<u64>, settlement: PasteSettlement) {
        let Some(slot) = self.slot.take() else {
            return;
        };
        self.standing = Standing::Reported;
        enqueue(
            slot,
            self.actor.clone(),
            QueuedReport::Paste(self.report_of(settlement)),
            not_before_boot_ms,
        );
    }
}

impl Drop for PasteHold {
    fn drop(&mut self) {
        match self.standing {
            Standing::Reported => {}
            Standing::Claimed => self.queue(None, PasteSettlement::Restored),
            Standing::Dispatched => self.queue(None, PasteSettlement::Unknown),
        }
    }
}

/// Why the daemon made no claim of a binding for a paste.
#[derive(Debug)]
pub enum PasteNotClaimed {
    /// This worker has no control daemon, so nothing was asked.
    NoDaemon,
    /// The daemon is of another release than this worker, so nothing was sent.
    OtherRelease,
    /// The daemon was asked and did not say: it may commit the claim until the claim's deadline, and
    /// the report that nothing was pasted is queued to be made once that deadline has passed.
    NoAnswer,
    /// The daemon answered that it makes no claim, and a refusal that says so proves it made none.
    Refused(ProtocolError),
}

impl Drafts {
    /// Claims one binding for a paste of its path, and holds the claim.
    ///
    /// The place `slot` reserved is the claim's: its report takes it. A daemon that refuses made no
    /// claim, and the place is given back. A daemon that was asked and did not answer may still
    /// commit the claim until the deadline the request carried, so the report that nothing was
    /// pasted is queued to be made once that deadline has passed.
    ///
    /// # Errors
    ///
    /// Returns why no claim stands.
    pub async fn begin_paste(
        &self,
        actor: &ActorId,
        slot: ReportSlot,
        begin: PasteBegin,
        within: Duration,
    ) -> Result<(PasteHold, InsertionClaim), PasteNotClaimed> {
        let link = self.link().ok_or(PasteNotClaimed::NoDaemon)?;
        match link
            .ask_checked(
                actor,
                DraftStep::PasteBegin(begin.clone()),
                within,
                of_this_release,
            )
            .await
        {
            Ok(Some(DraftAnswer::PasteClaim(claim))) => {
                self.ensure_reporter();
                Ok((PasteHold::new(slot, actor.clone(), begin), *claim))
            }
            Ok(None) => Err(PasteNotClaimed::OtherRelease),
            Err(Asked::Refused(error)) if error.retry != RetryCategory::OutcomeUnknown => {
                Err(PasteNotClaimed::Refused(error))
            }
            Ok(Some(_)) | Err(_) => {
                self.ensure_reporter();
                let not_before = begin.deadline_boot_ms.get();
                PasteHold::new(slot, actor.clone(), begin)
                    .report_after(not_before, PasteSettlement::Restored);
                Err(PasteNotClaimed::NoAnswer)
            }
        }
    }

    /// Reports what a paste came to, and answers with what the daemon committed.
    ///
    /// The report is made now, and the answer holds the draft's revision after it. A daemon that
    /// cannot be reached, or that does not say, is asked again by the queue, and this answers with
    /// why it did not say.
    ///
    /// # Errors
    ///
    /// Returns why the daemon did not record the report now.
    pub async fn report_paste(
        &self,
        mut hold: PasteHold,
        settlement: PasteSettlement,
    ) -> Result<PasteReported, Asked> {
        let Some(slot) = hold.slot.take() else {
            return Err(Asked::Unreached(
                "the paste was already reported".to_owned(),
            ));
        };
        hold.standing = Standing::Reported;
        let report = hold.report_of(settlement);
        let answer = match self.link() {
            Some(link) => {
                link.ask(
                    &hold.actor,
                    DraftStep::PasteReport(report.clone()),
                    REPORT_DEADLINE,
                )
                .await
            }
            None => Err(Asked::Unreached(
                "this worker has no control daemon to report to".to_owned(),
            )),
        };
        match answer {
            Ok(DraftAnswer::PasteReported(reported)) => {
                if reported.settlement != report.outcome
                    || reported.draft_revision <= report.shown_revision
                {
                    return Err(Asked::Refused(ProtocolError::new(
                        ErrorCode::OutcomeUnknown,
                        kr_protocol::paste::PasteReason::PartMayBePasted.words(),
                    )));
                }
                Ok(reported)
            }
            Ok(_) => {
                enqueue(slot, hold.actor.clone(), QueuedReport::Paste(report), None);
                Err(Asked::Unreached(
                    "the control daemon answered with something else".to_owned(),
                ))
            }
            Err(asked) if asked.retry_paste_report() => {
                enqueue(slot, hold.actor.clone(), QueuedReport::Paste(report), None);
                Err(asked)
            }
            Err(asked) => Err(asked),
        }
    }

    /// Starts the task that delivers reports, once, where a runtime is running.
    ///
    /// Called with every claim a worker makes; a worker that never claims never starts it.
    fn ensure_reporter(&self) {
        let reporter = &self.reporter;
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let Some(receiver) = reporter
            .receiver
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        else {
            return;
        };
        let link = Arc::clone(&reporter.link);
        let waiting = Arc::clone(&reporter.waiting);
        runtime.spawn(deliver(receiver, link, waiting));
    }

    /// How many reports have not been recorded or refused for good.
    #[must_use]
    pub fn reports_waiting(&self) -> usize {
        self.reporter
            .waiting
            .load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// Delivers the reports in the order they were made, until the queue is dropped.
async fn deliver(
    mut receiver: mpsc::UnboundedReceiver<Waiting>,
    link: Arc<Mutex<Option<Arc<DaemonLink>>>>,
    waiting: Arc<std::sync::atomic::AtomicUsize>,
) {
    let mut pending: VecDeque<Waiting> = VecDeque::new();
    let mut delay = FIRST_RETRY;
    loop {
        if pending.is_empty() {
            match receiver.recv().await {
                Some(next) => pending.push_back(next),
                None => return,
            }
        }
        while let Ok(next) = receiver.try_recv() {
            pending.push_back(next);
        }
        let Some(head) = pending.front() else {
            continue;
        };
        // A report for a claim the daemon may still commit waits for the claim's deadline, after
        // which it cannot.
        // The clock is read again after each sleep, because a sleep can end before the counter it
        // is measured against has passed the time.
        if let Some(not_before) = head.not_before_boot_ms {
            loop {
                let now = kr_ipc::clock::boot_elapsed_ms();
                if now > not_before {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(not_before - now + 1)).await;
            }
        }
        let daemon = link.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let answer = match daemon {
            Some(daemon) => {
                daemon
                    .ask(&head.actor, head.report.step(), REPORT_DEADLINE)
                    .await
            }
            None => Err(Asked::Unreached(
                "this worker has no control daemon to report to".to_owned(),
            )),
        };
        match answer {
            // Recorded: it is done, and the place is given back.
            Ok(_) => {}
            // Refused for good, or already settled otherwise: asking again changes nothing.
            Err(asked) if !head.report.retry(&asked) => {}
            Err(_) => {
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(LONGEST_RETRY);
                continue;
            }
        }
        delay = FIRST_RETRY;
        pending.pop_front();
        waiting.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use kr_protocol::hello::ActionWindow;
    use kr_protocol::identity::{BootIdentity, BootIdentitySource};
    use kr_protocol::ids::{
        ActionId, ActionWindowId, BootEpoch, ConnectionId, EnvironmentId, TransferId,
    };
    use kr_protocol::local::{LocalHelloAck, LocalPeer, LocalRole};
    use kr_protocol::scalars::{Bytes, DurationMs, Nullable, TimestampMs, U64, Uuid};
    use kr_protocol::transfer::InsertionState;

    /// What a scripted control daemon does with a claim it is asked.
    #[derive(Clone, Copy)]
    enum Claim {
        /// Reads it and closes the connection: the worker hears nothing.
        Closes,
        /// Answers that it cannot say what became of it.
        CannotSay,
        /// Answers that it will not, for good.
        Refuses,
    }

    /// A control daemon's rendezvous endpoint, scripted: it acknowledges every hello, deals with a
    /// claim as `claim` says, and records the boot-clock reading at which each report arrives.
    fn scripted(
        path: &Path,
        claim: Claim,
    ) -> (
        tokio::task::JoinHandle<()>,
        tokio::sync::mpsc::UnboundedReceiver<u64>,
    ) {
        let endpoint = Endpoint::from_path(path).expect("an endpoint");
        let listener = kr_ipc::endpoint::Listener::bind(&endpoint).expect("binds");
        let (reports, arrived) = tokio::sync::mpsc::unbounded_channel();
        let serving = tokio::spawn(async move {
            loop {
                let Ok((connection, _peer)) = listener.accept().await else {
                    return;
                };
                let reports = reports.clone();
                tokio::spawn(async move {
                    let (mut reader, mut writer) = split(connection, StreamKind::Control);
                    let Ok(ControlFrame::Hello(_)) = reader.read_message().await else {
                        return;
                    };
                    let acknowledgement = LocalHelloAck {
                        selected_version: PROTOCOL_VERSION,
                        role: LocalRole::Controller,
                        connection_id: ConnectionId::new(Uuid::from_bytes([1; 16])),
                        environment_id: EnvironmentId::new(Uuid::from_bytes([2; 16])),
                        boot_identity: BootIdentity {
                            source: BootIdentitySource::BootTime,
                            value: Bytes::from(vec![3; 8]),
                        },
                        peer: LocalPeer {
                            uid: U64::new(0),
                            gid: U64::new(0),
                            pid: Nullable::null(),
                        },
                        action_window: ActionWindow {
                            action_window_id: ActionWindowId::new("window").expect("an id"),
                            connection_id: ConnectionId::new(Uuid::from_bytes([1; 16])),
                            boot_epoch: BootEpoch::new(1),
                            issued_at_ms: TimestampMs::new(1),
                            valid_for_ms: DurationMs::new(1000),
                        },
                        capabilities: CanonicalSet::new(),
                        max_receive: ReceiveLimits::default(),
                        build: None,
                    };
                    if writer
                        .write_message(&ControlFrame::HelloAck(Box::new(acknowledgement)))
                        .await
                        .is_err()
                    {
                        return;
                    }
                    let Ok(ControlFrame::DraftWanted(wanted)) = reader.read_message().await else {
                        return;
                    };
                    let answer = match wanted.step {
                        DraftStep::Report(_) => {
                            let _ = reports.send(kr_ipc::clock::boot_elapsed_ms());
                            DraftAnswer::Reported(InsertionState::Failed)
                        }
                        DraftStep::Begin(_) => match claim {
                            Claim::Closes => return,
                            Claim::CannotSay => DraftAnswer::Refused(ProtocolError::new(
                                ErrorCode::OutcomeUnknown,
                                "the claim may have been made",
                            )),
                            Claim::Refuses => DraftAnswer::Refused(ProtocolError::new(
                                ErrorCode::DraftConflict,
                                "no",
                            )),
                        },
                        DraftStep::Facts { .. }
                        | DraftStep::Submission { .. }
                        | DraftStep::PasteBegin(_)
                        | DraftStep::PasteReport(_) => return,
                    };
                    let _ = writer
                        .write_message(&ControlFrame::DraftAnswer(Box::new(answer)))
                        .await;
                });
            }
        });
        (serving, arrived)
    }

    fn claim_with_deadline(deadline_boot_ms: u64) -> InsertionBegin {
        InsertionBegin {
            action_id: ActionId::new(Uuid::from_bytes([4; 16])),
            draft_id: DraftId::new(Uuid::from_bytes([5; 16])),
            transfer_id: TransferId::new(Uuid::from_bytes([6; 16])),
            attempt: U64::new(0),
            max_count: U64::new(4),
            deadline_boot_ms: U64::new(deadline_boot_ms),
            at_submission: false,
        }
    }

    /// Asks the scripted daemon for a claim whose deadline is `after_ms` from now. Returns the
    /// deadline and the boot-clock reading at which a report reached the daemon: waited for where
    /// `a_report_follows`, and otherwise looked for once, after checking that none is queued.
    async fn claim_and_wait_for_the_report(
        claim: Claim,
        after_ms: u64,
        a_report_follows: bool,
    ) -> (u64, Option<u64>) {
        let host = kr_ipc::testing::TempHost::create();
        let path = host
            .environment()
            .rendezvous_endpoint()
            .expect("an endpoint")
            .as_path()
            .to_path_buf();
        let (_serving, mut arrived) = scripted(&path, claim);
        let drafts = Drafts::new();
        drafts.connect(DaemonLink::new(
            SessionId::new(Uuid::from_bytes([7; 16])),
            path,
        ));
        let deadline = kr_ipc::clock::boot_elapsed_ms() + after_ms;
        let actor = ActorId::new("local:test").expect("a principal");
        let slot = drafts.reserve().expect("a place for the report");
        let error = drafts
            .begin(
                &actor,
                slot,
                claim_with_deadline(deadline),
                Duration::from_secs(30),
            )
            .await
            .expect_err("the claim was not answered with a claim");
        drop(error);
        let report = if a_report_follows {
            tokio::time::timeout(Duration::from_secs(60), arrived.recv())
                .await
                .ok()
                .flatten()
        } else {
            assert_eq!(
                drafts.reports_waiting(),
                0,
                "a report is queued for a claim that was not made"
            );
            arrived.try_recv().ok()
        };
        (deadline, report)
    }

    /// A claim the daemon was asked for and did not answer, because the connection ended or the
    /// answer says it cannot tell, may still be committed by a daemon that was slow to get to it. A
    /// report that the offer failed is made only once the claim's deadline has passed, after which
    /// a daemon commits no claim, so the report cannot meet a claim that commits after it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_report_of_a_claim_nobody_answered_is_made_only_after_the_claims_deadline() {
        for claim in [Claim::Closes, Claim::CannotSay] {
            let (deadline, report) = claim_and_wait_for_the_report(claim, 1500, true).await;
            let at = report.expect("the report is made");
            assert!(
                at > deadline,
                "the report arrived at {at}, the deadline was {deadline}"
            );
        }
    }

    /// A claim the daemon refused for good was not made, and nothing is reported for it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_claim_the_daemon_refused_for_good_leaves_no_report_to_make() {
        let (_, report) = claim_and_wait_for_the_report(Claim::Refuses, 1500, false).await;
        assert_eq!(report, None);
    }
}

/// A control daemon's rendezvous endpoint, scripted for a paste. It exists for the cases of this
/// crate and of the handler's service-level cases; a shipped build holds none of it.
#[cfg(any(test, all(feature = "testing", feature = "paste-stand-in")))]
pub mod scripted_paste {
    use super::*;
    use kr_protocol::hello::ActionWindow;
    use kr_protocol::identity::{BootIdentity, BootIdentitySource};
    use kr_protocol::ids::{
        ActionWindowId, BootEpoch, BuildId, ConnectionId, DraftRevision, EnvironmentId, GrantId,
        TransferId,
    };
    use kr_protocol::insertion::BindingFacts;
    use kr_protocol::local::{LocalBuild, LocalPeer, LocalRole};
    use kr_protocol::scalars::{Bytes, Digest256, DurationMs, Nullable, TimestampMs, U64, Uuid};
    use kr_protocol::transfer::{AttachmentReadGrant, DraftState, InsertionMethod, InsertionState};

    /// The build a scripted daemon states in its acknowledgement of the hello.
    #[derive(Clone, Copy)]
    pub enum Build {
        /// This worker's release.
        ThisRelease,
        /// Another release.
        OtherRelease,
        /// None: a daemon from before builds were stated.
        Unstated,
    }

    /// What a scripted daemon does with a paste's claim.
    #[derive(Clone, Copy)]
    pub enum Claim {
        /// Answers with a claim.
        Answers,
        /// Reads it and closes the connection: the worker hears nothing.
        Closes,
        /// Answers that it will not, for good.
        Refuses,
    }

    /// What a scripted daemon does.
    #[derive(Clone, Copy)]
    pub struct Script {
        /// The build its acknowledgement states.
        pub build: Build,
        /// Whether to accept the worker's settlement offer on this link.
        pub settlement: bool,
        /// A different typed report answer, for contradictory-reply tests.
        pub reply: Option<PasteReported>,
        /// What it does with a claim.
        pub claim: Claim,
        /// How many reports it reads and closes the connection on before it records one.
        pub reports_lost: usize,
        /// A settlement the daemon kept without its result under privacy mode.
        pub withheld: Option<kr_protocol::ids::ActionId>,
        /// Whether the grant of a claim it gives is still live; one that is not expired long ago.
        pub grant_live: bool,
    }

    impl Script {
        /// A daemon of this release that answers every claim with a live grant and records every
        /// report.
        pub const ANSWERS: Self = Self {
            build: Build::ThisRelease,
            settlement: true,
            reply: None,
            claim: Claim::Answers,
            reports_lost: 0,
            withheld: None,
            grant_live: true,
        };
    }

    /// What a scripted daemon was asked, and when on the boot clock.
    #[derive(Debug)]
    pub enum Seen {
        /// The worker read the draft.
        Facts,
        /// A claim.
        Begin,
        /// A report with its settlement and the boot-clock reading it arrived at.
        Report(Box<PasteReport>, u64),
        /// The worker offered settlement and this script declined it.
        Unselected,
    }

    /// The draft a scripted daemon holds.
    #[must_use]
    pub fn draft() -> DraftId {
        DraftId::new(Uuid::from_bytes([5; 16]))
    }

    /// The one file of that draft.
    #[must_use]
    pub fn transfer() -> TransferId {
        TransferId::new(Uuid::from_bytes([6; 16]))
    }

    /// The path of the grant a scripted daemon gives.
    pub const GRANT_PATH: &str = "/staging/file.png";

    fn facts_of(
        session: SessionId,
        draft_id: DraftId,
        transfer_id: TransferId,
        attempt: U64,
        claimed: bool,
    ) -> DraftFacts {
        DraftFacts {
            draft_id,
            revision: DraftRevision::new(if claimed { 7 } else { 6 }),
            state: DraftState::Open,
            session_id: Nullable::some(session),
            application_instance_id: Nullable::null(),
            bindings: vec![BindingFacts {
                transfer_id,
                attempt,
                insertion_method: InsertionMethod::ManualTerminalWorkflow,
                state: if claimed {
                    InsertionState::Inserting
                } else {
                    InsertionState::Recorded
                },
                media_type: "image/png".to_owned(),
                byte_len: U64::new(64),
                content_digest: Digest256::from_bytes([7; 32]),
                external_destination: Nullable::null(),
            }],
        }
    }

    fn claim_for(session: SessionId, begin: &PasteBegin, grant_live: bool) -> InsertionClaim {
        InsertionClaim {
            facts: facts_of(
                session,
                begin.draft_id,
                begin.transfer_id,
                begin.attempt,
                true,
            ),
            grant: AttachmentReadGrant {
                grant_id: GrantId::new(Uuid::from_bytes([2; 16])),
                environment_id: EnvironmentId::new(Uuid::from_bytes([3; 16])),
                transfer_id: begin.transfer_id,
                insertion_method: InsertionMethod::ManualTerminalWorkflow,
                host_path: GRANT_PATH.to_owned(),
                expires_at_ms: TimestampMs::new(if grant_live {
                    kr_ipc::now_ms().get().saturating_add(3_600_000)
                } else {
                    9
                }),
            },
        }
    }

    /// A control daemon's rendezvous endpoint, scripted for a paste: it acknowledges every hello
    /// with the build the script says, answers a claim as the script says, records every report
    /// with the boot-clock reading it arrived at, and answers each with the settlement it carried
    /// and the revision 8.
    #[must_use]
    pub fn scripted(
        path: &Path,
        script: Script,
    ) -> (
        tokio::task::JoinHandle<()>,
        tokio::sync::mpsc::UnboundedReceiver<Seen>,
    ) {
        scripted_with(path, script, None)
    }

    /// What a case runs when the daemon has read a claim and has not yet answered it.
    pub type OnClaim = Arc<dyn Fn() + Send + Sync>;

    /// As [`scripted`], and runs `on_claim`, when there is one, after each claim is read and before
    /// it is answered. The daemon also answers the question about the draft's facts, with one file
    /// at attempt 1.
    #[must_use]
    pub fn scripted_with(
        path: &Path,
        script: Script,
        on_claim: Option<OnClaim>,
    ) -> (
        tokio::task::JoinHandle<()>,
        tokio::sync::mpsc::UnboundedReceiver<Seen>,
    ) {
        let endpoint = Endpoint::from_path(path).expect("an endpoint");
        let listener = kr_ipc::endpoint::Listener::bind(&endpoint).expect("binds");
        let (seen, arrived) = tokio::sync::mpsc::unbounded_channel();
        let lost = Arc::new(std::sync::atomic::AtomicUsize::new(script.reports_lost));
        let serving = tokio::spawn(async move {
            loop {
                let Ok((connection, _peer)) = listener.accept().await else {
                    return;
                };
                let seen = seen.clone();
                let lost = Arc::clone(&lost);
                let on_claim = on_claim.clone();
                tokio::spawn(async move {
                    let (mut reader, mut writer) = split(connection, StreamKind::Control);
                    let Ok(ControlFrame::Hello(hello)) = reader.read_message().await else {
                        return;
                    };
                    let release = release_of(&crate::build_id()).to_owned();
                    let build = |release: &str| {
                        LocalBuild::this(
                            BuildId::new(format!("kr-controller/{release}")).expect("a build id"),
                        )
                    };
                    let acknowledgement = LocalHelloAck {
                        selected_version: PROTOCOL_VERSION,
                        role: LocalRole::Rendezvous,
                        connection_id: ConnectionId::new(Uuid::from_bytes([1; 16])),
                        environment_id: EnvironmentId::new(Uuid::from_bytes([2; 16])),
                        boot_identity: BootIdentity {
                            source: BootIdentitySource::BootTime,
                            value: Bytes::from(vec![3; 8]),
                        },
                        peer: LocalPeer {
                            uid: U64::new(0),
                            gid: U64::new(0),
                            pid: Nullable::null(),
                        },
                        action_window: ActionWindow {
                            action_window_id: ActionWindowId::new("window").expect("an id"),
                            connection_id: ConnectionId::new(Uuid::from_bytes([1; 16])),
                            boot_epoch: BootEpoch::new(1),
                            issued_at_ms: TimestampMs::new(1),
                            valid_for_ms: DurationMs::new(1000),
                        },
                        capabilities: if script.settlement {
                            hello.capabilities
                        } else {
                            if kr_protocol::paste::supports_paste_settlement(&hello.capabilities) {
                                let _ = seen.send(Seen::Unselected);
                            }
                            CanonicalSet::new()
                        },
                        max_receive: ReceiveLimits::default(),
                        build: match script.build {
                            Build::ThisRelease => Some(build(&release)),
                            Build::OtherRelease => Some(build("0.0.0-other")),
                            Build::Unstated => None,
                        },
                    };
                    if writer
                        .write_message(&ControlFrame::HelloAck(Box::new(acknowledgement)))
                        .await
                        .is_err()
                    {
                        return;
                    }
                    let Ok(ControlFrame::DraftWanted(wanted)) = reader.read_message().await else {
                        return;
                    };
                    let answer = match wanted.step {
                        DraftStep::Facts { draft_id } => {
                            let _ = seen.send(Seen::Facts);
                            DraftAnswer::Facts(facts_of(
                                wanted.session_id,
                                draft_id,
                                transfer(),
                                U64::new(1),
                                false,
                            ))
                        }
                        DraftStep::PasteBegin(begin) => {
                            let _ = seen.send(Seen::Begin);
                            if let Some(on_claim) = &on_claim {
                                on_claim();
                            }
                            match script.claim {
                                Claim::Answers => DraftAnswer::PasteClaim(Box::new(claim_for(
                                    wanted.session_id,
                                    &begin,
                                    script.grant_live,
                                ))),
                                Claim::Closes => return,
                                Claim::Refuses => DraftAnswer::Refused(ProtocolError::new(
                                    ErrorCode::DraftConflict,
                                    "no",
                                )),
                            }
                        }
                        DraftStep::PasteReport(report) => {
                            let _ = seen.send(Seen::Report(
                                Box::new(report.clone()),
                                kr_ipc::clock::boot_elapsed_ms(),
                            ));
                            let before = lost.load(std::sync::atomic::Ordering::SeqCst);
                            if before > 0 {
                                lost.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                                return;
                            }
                            if script.withheld == Some(report.action_id) {
                                DraftAnswer::Refused(ProtocolError::new(
                                    ErrorCode::OutcomeUnknown,
                                    "the result of this paste is not kept",
                                ))
                            } else {
                                DraftAnswer::PasteReported(script.reply.unwrap_or(PasteReported {
                                    settlement: report.outcome,
                                    draft_revision: DraftRevision::new(8),
                                }))
                            }
                        }
                        _ => return,
                    };
                    let _ = writer
                        .write_message(&ControlFrame::DraftAnswer(Box::new(answer)))
                        .await;
                });
            }
        });
        (serving, arrived)
    }

    /// The next report the daemon was sent, with the boot-clock reading it arrived at. Each wait
    /// has its own bound, and a daemon that was sent none fails the case at it.
    ///
    /// # Panics
    ///
    /// When no report arrives in time.
    pub async fn next_report(
        seen: &mut tokio::sync::mpsc::UnboundedReceiver<Seen>,
    ) -> (PasteSettlement, u64) {
        for _ in 0..8 {
            match tokio::time::timeout(Duration::from_secs(60), seen.recv())
                .await
                .expect("the daemon was sent a report in time")
                .expect("the scripted daemon is running")
            {
                Seen::Facts | Seen::Begin => {}
                Seen::Unselected => panic!("settlement was not negotiated"),
                Seen::Report(report, at) => return (report.outcome, at),
            }
        }
        panic!("the daemon was sent no report");
    }
}

#[cfg(all(test, unix))]
mod paste_tests {
    use super::scripted_paste::{Build, Claim, Script, Seen, next_report, scripted};
    use super::*;
    use kr_protocol::ids::{ActionId, DraftRevision, TransferId};
    use kr_protocol::scalars::{Digest256, U64, Uuid};
    use kr_protocol::signal::SignalAgent;

    fn begin_by(deadline_boot_ms: u64) -> PasteBegin {
        PasteBegin {
            action_id: ActionId::new(Uuid::from_bytes([4; 16])),
            draft_id: DraftId::new(Uuid::from_bytes([5; 16])),
            transfer_id: TransferId::new(Uuid::from_bytes([6; 16])),
            shown_revision: DraftRevision::new(6),
            binding_occurrence: DraftRevision::new(4),
            attempt: U64::new(1),
            payload_digest: Digest256::from_bytes([9; 32]),
            product: SignalAgent::ClaudeCode,
            group: U64::new(4242),
            deadline_boot_ms: U64::new(deadline_boot_ms),
        }
    }

    fn actor() -> ActorId {
        ActorId::new("local:test").expect("a principal")
    }

    struct Rig {
        drafts: Drafts,
        seen: tokio::sync::mpsc::UnboundedReceiver<Seen>,
        _serving: tokio::task::JoinHandle<()>,
        // Declared last: the directory is removed after every field above has let go of its files.
        _host: kr_ipc::testing::TempHost,
    }

    fn rig(script: Script) -> Rig {
        let host = kr_ipc::testing::TempHost::create();
        let path = host
            .environment()
            .rendezvous_endpoint()
            .expect("an endpoint")
            .as_path()
            .to_path_buf();
        let (serving, seen) = scripted(&path, script);
        let drafts = Drafts::new();
        drafts.connect(DaemonLink::new(
            SessionId::new(Uuid::from_bytes([7; 16])),
            path,
        ));
        Rig {
            drafts,
            seen,
            _host: host,
            _serving: serving,
        }
    }

    const ANSWERS: Script = Script::ANSWERS;

    async fn claimed(rig: &Rig) -> PasteHold {
        let slot = rig.drafts.reserve().expect("a place for the report");
        let (hold, claim) = rig
            .drafts
            .begin_paste(
                &actor(),
                slot,
                begin_by(kr_ipc::clock::boot_elapsed_ms() + 30_000),
                Duration::from_secs(30),
            )
            .await
            .expect("a claim");
        assert_eq!(claim.grant.host_path, "/staging/file.png");
        hold
    }

    /// A claim that ends before anything was dispatched is reported as restored: nothing was
    /// written, and the binding is put back.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_paste_dropped_before_the_dispatch_reports_that_it_was_restored() {
        let mut rig = rig(ANSWERS);
        let hold = claimed(&rig).await;
        drop(hold);
        assert_eq!(
            next_report(&mut rig.seen).await.0,
            PasteSettlement::Restored
        );
    }

    /// A claim that ends after the dispatch marker and before the writer said anything is
    /// reported as unknown: the terminal may have taken the path.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_paste_dropped_after_the_dispatch_marker_reports_that_it_is_unknown() {
        let mut rig = rig(ANSWERS);
        let mut hold = claimed(&rig).await;
        hold.dispatched();
        drop(hold);
        assert_eq!(next_report(&mut rig.seen).await.0, PasteSettlement::Unknown);
    }

    /// A refusal inside the boundary that proves nothing was written is reported as refused.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_paste_refused_inside_the_boundary_reports_that_it_was_refused() {
        let mut rig = rig(ANSWERS);
        let mut hold = claimed(&rig).await;
        hold.dispatched();
        hold.refused();
        assert_eq!(next_report(&mut rig.seen).await.0, PasteSettlement::Refused);
    }

    /// A claim the daemon was asked for and did not answer may still be committed until its
    /// deadline, so the report that nothing was pasted is made only after the deadline has passed.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_restoring_of_a_claim_nobody_answered_is_reported_only_after_its_deadline() {
        let mut rig = rig(Script {
            claim: Claim::Closes,
            ..ANSWERS
        });
        let deadline = kr_ipc::clock::boot_elapsed_ms() + 1500;
        let slot = rig.drafts.reserve().expect("a place for the report");
        let refused = rig
            .drafts
            .begin_paste(&actor(), slot, begin_by(deadline), Duration::from_secs(30))
            .await
            .expect_err("no claim was answered");
        assert!(matches!(refused, PasteNotClaimed::NoAnswer), "{refused:?}");
        let (settlement, at) = next_report(&mut rig.seen).await;
        assert_eq!(settlement, PasteSettlement::Restored);
        assert!(
            at > deadline,
            "reported at {at}, the deadline was {deadline}"
        );
    }

    /// A claim the daemon refused for good was not made: nothing is reported for it, and the place
    /// is given back.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_paste_claim_the_daemon_refused_leaves_nothing_to_report() {
        let rig = rig(Script {
            claim: Claim::Refuses,
            ..ANSWERS
        });
        let slot = rig.drafts.reserve().expect("a place for the report");
        let refused = rig
            .drafts
            .begin_paste(
                &actor(),
                slot,
                begin_by(kr_ipc::clock::boot_elapsed_ms() + 30_000),
                Duration::from_secs(30),
            )
            .await
            .expect_err("the daemon refused");
        assert!(
            matches!(refused, PasteNotClaimed::Refused(_)),
            "{refused:?}"
        );
        assert_eq!(rig.drafts.reports_waiting(), 0);
    }

    /// A daemon of another release is sent nothing: the question is not asked, and nothing is
    /// queued. A daemon that states no build is asked.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_daemon_of_another_release_is_asked_nothing() {
        let mut other = rig(Script {
            build: Build::OtherRelease,
            ..ANSWERS
        });
        let slot = other.drafts.reserve().expect("a place for the report");
        let refused = other
            .drafts
            .begin_paste(
                &actor(),
                slot,
                begin_by(kr_ipc::clock::boot_elapsed_ms() + 30_000),
                Duration::from_secs(30),
            )
            .await
            .expect_err("another release");
        assert!(
            matches!(refused, PasteNotClaimed::OtherRelease),
            "{refused:?}"
        );
        assert!(other.seen.try_recv().is_err(), "the daemon was asked");
        assert_eq!(other.drafts.reports_waiting(), 0);

        let mut unstated = rig(Script {
            build: Build::Unstated,
            ..ANSWERS
        });
        let hold = claimed(&unstated).await;
        assert!(matches!(unstated.seen.recv().await, Some(Seen::Begin)));
        drop(hold);
    }

    /// The report is made now, and its answer is what the daemon committed.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn the_report_of_a_paste_answers_with_the_revision_the_daemon_committed() {
        let mut rig = rig(ANSWERS);
        let mut hold = claimed(&rig).await;
        hold.dispatched();
        let reported = rig
            .drafts
            .report_paste(hold, PasteSettlement::Pasted)
            .await
            .expect("the daemon recorded the report");
        assert_eq!(reported.settlement, PasteSettlement::Pasted);
        assert_eq!(reported.draft_revision, DraftRevision::new(8));
        assert_eq!(next_report(&mut rig.seen).await.0, PasteSettlement::Pasted);
        assert_eq!(rig.drafts.reports_waiting(), 0);
        assert!(rig.seen.try_recv().is_err(), "a second report was made");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_withheld_paste_refusal_does_not_start_another_delivery() {
        let mut rig = rig(Script {
            withheld: Some(begin_by(0).action_id),
            ..ANSWERS
        });
        let mut hold = claimed(&rig).await;
        hold.dispatched();
        let reply = rig.drafts.report_paste(hold, PasteSettlement::Pasted).await;
        assert!(matches!(
            reply,
            Err(Asked::Refused(error)) if error.code == ErrorCode::OutcomeUnknown
        ));
        assert_eq!(next_report(&mut rig.seen).await.0, PasteSettlement::Pasted);
        assert_eq!(rig.drafts.reports_waiting(), 0);
        assert!(rig.seen.try_recv().is_err());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_lost_answer_to_a_withheld_paste_does_not_block_a_later_report() {
        let mut rig = rig(Script {
            reports_lost: 1,
            withheld: Some(begin_by(0).action_id),
            ..ANSWERS
        });
        let mut hold = claimed(&rig).await;
        hold.dispatched();
        let reply = rig.drafts.report_paste(hold, PasteSettlement::Pasted).await;
        assert!(matches!(reply, Err(Asked::Unreached(_))));
        assert_eq!(next_report(&mut rig.seen).await.0, PasteSettlement::Pasted);
        assert_eq!(next_report(&mut rig.seen).await.0, PasteSettlement::Pasted);

        let mut begin = begin_by(kr_ipc::clock::boot_elapsed_ms() + 30_000);
        begin.action_id = ActionId::new(Uuid::from_bytes([19; 16]));
        let slot = rig.drafts.reserve().expect("a second report slot");
        let (later, _) = rig
            .drafts
            .begin_paste(&actor(), slot, begin, Duration::from_secs(30))
            .await
            .expect("another claim");
        // Drop before dispatch queues a restoration behind the first report.
        drop(later);
        assert_eq!(
            next_report(&mut rig.seen).await.0,
            PasteSettlement::Restored
        );
        for _ in 0..200 {
            if rig.drafts.reports_waiting() == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(rig.drafts.reports_waiting(), 0);
        assert!(rig.seen.try_recv().is_err());
    }

    /// A report the daemon did not record is answered with why, and is queued and made again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_report_the_daemon_did_not_record_is_queued_and_made_again() {
        let mut rig = rig(Script {
            reports_lost: 1,
            ..ANSWERS
        });
        let mut hold = claimed(&rig).await;
        hold.dispatched();
        let not_recorded = rig
            .drafts
            .report_paste(hold, PasteSettlement::Pasted)
            .await
            .expect_err("the first report was lost");
        assert!(not_recorded.can_be_asked_again(), "{not_recorded:?}");
        assert_eq!(next_report(&mut rig.seen).await.0, PasteSettlement::Pasted);
        assert_eq!(next_report(&mut rig.seen).await.0, PasteSettlement::Pasted);
        for _ in 0..200 {
            if rig.drafts.reports_waiting() == 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the queued report was never recorded");
    }
    async fn observed(rig: &mut Rig) -> Seen {
        tokio::time::timeout(Duration::from_secs(30), rig.seen.recv())
            .await
            .expect("scripted exchange timed out")
            .expect("the script is running")
    }

    async fn drained(drafts: &Drafts) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while drafts.reports_waiting() != 0 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("reports settled");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn settlement_requires_the_actual_claim_link_but_allows_legacy_facts() {
        let mut legacy = rig(Script {
            settlement: false,
            ..ANSWERS
        });
        let begin = begin_by(kr_ipc::clock::boot_elapsed_ms() + 30_000);
        let rejected = legacy
            .drafts
            .begin_paste(
                &actor(),
                legacy.drafts.reserve().unwrap(),
                begin.clone(),
                Duration::from_secs(30),
            )
            .await;
        assert!(matches!(rejected, Err(PasteNotClaimed::OtherRelease)));
        assert!(matches!(observed(&mut legacy).await, Seen::Unselected));
        assert_eq!(legacy.drafts.reports_waiting(), 0);
        let facts = legacy
            .drafts
            .facts(&actor(), begin.draft_id, Duration::from_secs(30))
            .await
            .unwrap();
        assert!(matches!(observed(&mut legacy).await, Seen::Facts));
        assert_eq!(facts.revision, begin.shown_revision);
        assert_eq!(facts.bindings[0].attempt, begin.attempt);
        assert!(legacy.seen.try_recv().is_err());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn settlement_keeps_the_identical_warning_and_guards_on_a_lost_report() {
        let mut rig = rig(Script {
            reports_lost: 1,
            ..ANSWERS
        });
        let mut hold = claimed(&rig).await;
        assert!(matches!(observed(&mut rig).await, Seen::Begin));
        let original = hold.begin.clone();
        hold.dispatched();
        let error = rig
            .drafts
            .report_paste(hold, PasteSettlement::PastedWithOpenRequest)
            .await
            .unwrap_err();
        assert!(matches!(error, Asked::Unreached(_)));
        let Seen::Report(first, _) = observed(&mut rig).await else {
            panic!("initial report")
        };
        let Seen::Report(later, _) = observed(&mut rig).await else {
            panic!("deferred report")
        };
        assert_eq!(first.outcome, PasteSettlement::PastedWithOpenRequest);
        assert_eq!(first.action_id, original.action_id);
        assert_eq!(first.draft_id, original.draft_id);
        assert_eq!(first.transfer_id, original.transfer_id);
        assert_eq!(first.shown_revision, original.shown_revision);
        assert_eq!(first.binding_occurrence, original.binding_occurrence);
        assert_eq!(first.attempt, original.attempt);
        assert_eq!(first.payload_digest, original.payload_digest);
        assert_eq!(first.group, original.group);
        assert_eq!(first.product, original.product);
        assert_eq!(
            kr_cbor::to_canonical_vec(&first).unwrap(),
            kr_cbor::to_canonical_vec(&later).unwrap()
        );
        drained(&rig.drafts).await;
        assert!(rig.seen.try_recv().is_err());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn settlement_rechecks_each_delivery_and_preserves_queue_order() {
        let mut selected = rig(ANSWERS);
        let mut legacy = rig(Script {
            settlement: false,
            ..ANSWERS
        });
        let mut first = claimed(&selected).await;
        first.dispatched();
        let mut second = begin_by(kr_ipc::clock::boot_elapsed_ms() + 30_000);
        second.action_id = ActionId::new(Uuid::from_bytes([17; 16]));
        let (later, _) = selected
            .drafts
            .begin_paste(
                &actor(),
                selected.drafts.reserve().unwrap(),
                second.clone(),
                Duration::from_secs(30),
            )
            .await
            .unwrap();
        for _ in 0..2 {
            assert!(matches!(observed(&mut selected).await, Seen::Begin));
        }
        let reconnect = selected.drafts.link().unwrap();
        selected
            .drafts
            .connect(legacy.drafts.link().unwrap().as_ref().clone());
        let unanswered = selected
            .drafts
            .report_paste(first, PasteSettlement::PastedWithOpenRequest)
            .await;
        assert!(matches!(unanswered, Err(Asked::Unreached(_))));
        drop(later);
        // One direct and one deferred connection, neither permitted to send the report.
        for _ in 0..2 {
            assert!(matches!(observed(&mut legacy).await, Seen::Unselected));
        }
        assert_eq!(selected.drafts.reports_waiting(), 2);
        selected.drafts.connect(reconnect.as_ref().clone());
        let Seen::Report(sent, _) = observed(&mut selected).await else {
            panic!("expected original report")
        };
        assert_eq!(sent.action_id, begin_by(0).action_id);
        assert_eq!(sent.outcome, PasteSettlement::PastedWithOpenRequest);
        let Seen::Report(restored, _) = observed(&mut selected).await else {
            panic!("expected later restoration")
        };
        assert_eq!(restored.action_id, second.action_id);
        assert_eq!(restored.outcome, PasteSettlement::Restored);
        drained(&selected.drafts).await;
        assert!(selected.seen.try_recv().is_err());
        while let Ok(event) = legacy.seen.try_recv() {
            assert!(matches!(event, Seen::Unselected));
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn settlement_never_turns_a_withheld_warning_into_an_ordinary_paste() {
        let mut rig = rig(Script {
            withheld: Some(begin_by(0).action_id),
            ..ANSWERS
        });
        let mut hold = claimed(&rig).await;
        hold.dispatched();
        let reply = rig
            .drafts
            .report_paste(hold, PasteSettlement::PastedWithOpenRequest)
            .await;
        assert!(matches!(reply,Err(Asked::Refused(e)) if e.code==ErrorCode::OutcomeUnknown));
        assert_eq!(
            next_report(&mut rig.seen).await.0,
            PasteSettlement::PastedWithOpenRequest
        );
        assert_eq!(rig.drafts.reports_waiting(), 0);
        assert!(rig.seen.try_recv().is_err());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn settlement_preserves_a_confirmed_warning_and_rejects_mismatched_answers() {
        let warned = PasteSettlement::PastedWithOpenRequest;
        for (settlement, revision) in [
            (warned, 8),
            (warned, 6),
            (PasteSettlement::Pasted, 8),
            (PasteSettlement::Restored, 8),
        ] {
            let answer = PasteReported {
                settlement,
                draft_revision: DraftRevision::new(revision),
            };
            let mut rig = rig(Script {
                reply: Some(answer),
                ..ANSWERS
            });
            let mut hold = claimed(&rig).await;
            hold.dispatched();
            let result = rig.drafts.report_paste(hold, warned).await;
            match (settlement, revision) {
                (PasteSettlement::PastedWithOpenRequest, 8) => assert_eq!(result.unwrap(), answer),
                _ => assert!(
                    matches!(result,Err(Asked::Refused(error)) if error.code==ErrorCode::OutcomeUnknown)
                ),
            }
            assert_eq!(next_report(&mut rig.seen).await.0, warned);
            assert_eq!(rig.drafts.reports_waiting(), 0);
            assert!(rig.seen.try_recv().is_err());
        }
    }
}

#[cfg(test)]
mod asked {
    use super::*;

    #[test]
    fn the_release_preserves_everything_after_the_program_name() {
        let build = |name: &str| kr_protocol::ids::BuildId::new(name).expect("a build");
        assert_eq!(release_of(&build("kr-controller/0.2.0")), "0.2.0");
        assert_eq!(release_of(&build("kr-worker/dev/0.2.0")), "dev/0.2.0");
        assert_eq!(release_of(&build("no-prefix")), "no-prefix");
    }

    #[test]
    fn a_refusal_that_cannot_say_what_became_of_the_question_is_no_answer() {
        let cannot_say = Asked::Refused(ProtocolError::new(ErrorCode::OutcomeUnknown, "maybe"));
        assert!(cannot_say.is_unanswered());
        assert!(cannot_say.can_be_asked_again());
        assert!(!cannot_say.retry_paste_report());
        let no = Asked::Refused(ProtocolError::new(ErrorCode::DraftConflict, "no"));
        assert!(!no.is_unanswered());
        assert!(!no.can_be_asked_again());
        let later = Asked::Refused(ProtocolError::new(ErrorCode::ResourceUnavailable, "later"));
        assert!(!later.is_unanswered());
        assert!(later.can_be_asked_again());
        assert!(later.retry_paste_report());
        assert!(!no.retry_paste_report());
        assert!(Asked::Unreached("down".to_owned()).retry_paste_report());
        assert!(Asked::Unreached("down".to_owned()).is_unanswered());
        assert!(matches!(
            cannot_say.into_error(),
            crate::broker::BrokerError::ResourceUnavailable { .. }
        ));
    }
}
