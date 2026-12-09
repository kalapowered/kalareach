//! The question ledger: what an agent asks, and what a person answers.
//!
//! One worker owns the questions of one session, because the worker is what knows the session is
//! still running and what the processes inside it are. Everything here is reached over the
//! worker's private socket, and the two surfaces on it are kept apart:
//!
//! | Surface | Methods | Who may use it |
//! | --- | --- | --- |
//! | Source | `question.create`, `question.read_own`, `question.cancel_own`, `alert.create` | A helper the worker has bound to this session, holding the token for that question |
//! | Answering | `question.read`, `question.answer`, `question.cancel` | A local owner or a paired actor with the rights for this session |
//!
//! Source ownership never becomes a human answer: the four source methods cannot answer anything,
//! and the three answering methods do not need the caller token. That separation is section 11's,
//! and it is the reason an agent cannot resolve its own question.
//!
//! | Module | What it owns |
//! | --- | --- |
//! | [`binding`] | Binding a calling process to this session, from what the kernel says |
//! | [`store`] | The durable ledger: states, revisions, de-duplication and expiry |
//! | [`token`] | Issuing, sealing and checking the per-question caller token |
//! | [`error`] | The failures above, each mapped to one stable protocol code |

pub mod binding;
pub mod error;
pub mod items;
pub mod store;
pub mod token;

use std::sync::Mutex;

use kr_protocol::ids::{ActorId, DeviceId, SessionEpoch, SessionId};
use kr_protocol::question::{
    AlertCreateParams, AlertCreateResult, ItemCreateParams, ItemCreateResult, ItemInput, ItemReach,
    MAX_AGENT_NAME_BYTES, MAX_ALERT_TEXT_BYTES, Question, QuestionAnswer, QuestionAnswerParams,
    QuestionCancelOwnParams, QuestionCancelParams, QuestionCreateParams, QuestionCreateResult,
    QuestionEvent, QuestionEventKind, QuestionOwnResult, QuestionReadOwnParams, QuestionReadParams,
    QuestionReadResult, QuestionState, bounded_expiry, build_choices, check_answer,
    check_link_address, check_text,
};

pub use crate::questions::binding::{
    AgentBinding, AgentBindings, AgentPlacement, SessionBoundary, VerifiedSource,
};
pub use crate::questions::error::{QuestionError, Result, SETUP_INSTRUCTION};
pub use crate::questions::store::Now;

use crate::production::OrderStamp;

use crate::questions::store::{Resolved, Store};

/// What one resolution of a question left behind, as this worker keeps it.
///
/// It is the question as it stood once the answer or the cancellation was recorded, and it is what
/// the journal retains as the action's result. It is never what a caller is sent: each answer is
/// built from it for the reader who is to see it
/// ([`crate::history_filter::retained::shown_result`]), so what a reader is shown follows its
/// authority at the moment it reads, and what is kept does not change.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Resolution {
    /// The question as it stood after the resolution.
    pub question: Question,
}

/// The session's questions, and the waiters watching them.
#[derive(Debug)]
pub struct Questions {
    store: Mutex<Store>,
    /// Woken whenever any question changes.
    ///
    /// A long poll is a subscription, not a held transaction: a waiter sleeps here and re-reads
    /// the question it cares about when it wakes, so nothing holds the ledger open while a person
    /// thinks.
    changed: tokio::sync::Notify,
    /// The qualified bridge that says which agent binding a source asks under, when there is one.
    agents: Option<std::sync::Arc<dyn AgentBindings>>,
    /// The program that stands in for the shipped link program in this host's own tests. Compiled
    /// away in every shipped build, where the program is the one beside this worker.
    #[cfg(feature = "testing")]
    item_program: Mutex<Option<std::path::PathBuf>>,
}

impl Questions {
    /// Opens the ledger for one session.
    ///
    /// # Errors
    ///
    /// Returns [`QuestionError::Unavailable`] when the ledger cannot be opened.
    pub fn open(
        journal_path: Option<&std::path::Path>,
        session_id: SessionId,
        session_epoch: SessionEpoch,
    ) -> Result<Self> {
        Ok(Self::from_store(Store::open(
            journal_path,
            session_id,
            session_epoch,
        )?))
    }

    pub(crate) fn on_connection(
        connection: rusqlite::Connection,
        session_id: SessionId,
        session_epoch: SessionEpoch,
    ) -> Result<Self> {
        Ok(Self::from_store(Store::on_connection(
            connection,
            session_id,
            session_epoch,
        )?))
    }

    fn from_store(store: Store) -> Self {
        Self {
            store: Mutex::new(store),
            changed: tokio::sync::Notify::new(),
            agents: None,
            #[cfg(feature = "testing")]
            item_program: Mutex::new(None),
        }
    }

    /// Names the program that this ledger takes for the link program, for this host's own tests.
    ///
    /// No `kr-open-link` stands beside a test worker, so a case names the program it runs. The
    /// name is held for this ledger alone, and nothing outside a build with the `testing` feature
    /// can reach it.
    ///
    /// # Panics
    ///
    /// Panics when the lock is poisoned.
    #[cfg(feature = "testing")]
    pub fn take_this_for_the_link_program(&self, program: &std::path::Path) {
        *self.item_program.lock().expect("the lock is not poisoned") =
            std::fs::canonicalize(program).ok();
    }

    /// Returns the program a link item must come from.
    #[cfg(unix)]
    fn link_program(&self) -> Option<std::path::PathBuf> {
        #[cfg(feature = "testing")]
        if let Some(program) = self
            .item_program
            .lock()
            .expect("the lock is not poisoned")
            .clone()
        {
            return Some(program);
        }
        crate::questions::items::item_program_beside_worker()
    }

    /// Checks that the caller is running the link program, which is what carries a link item.
    ///
    /// This proves only that the program carried the call: any program of the session can run it
    /// with any address of the scheme it accepts, and the words a phone shows are the guard.
    /// Windows refuses every call: this host reads the executable of a caller as a path on Unix
    /// only. Called before the dispatch marker.
    ///
    /// # Errors
    ///
    /// Returns [`QuestionError::NotTheLinkProgram`] for any other caller.
    pub fn check_item_program(&self, source: &VerifiedSource) -> Result<()> {
        #[cfg(unix)]
        {
            let running = u32::try_from(source.process.pid.get())
                .ok()
                .and_then(crate::questions::binding::executable_path_of)
                .and_then(|path| std::fs::canonicalize(path).ok());
            if running.is_some() && running == self.link_program() {
                return Ok(());
            }
            Err(QuestionError::NotTheLinkProgram(
                "a link is offered through the link program this host ships, and no other",
            ))
        }
        #[cfg(not(unix))]
        {
            let _ = source;
            Err(QuestionError::NotTheLinkProgram(
                "this platform does not offer links to a phone",
            ))
        }
    }

    /// Stops the commit of the next question, for this host's own tests.
    ///
    /// Returns the end that says the commit has arrived, and the end that lets it go. The stop
    /// fires once.
    ///
    /// # Panics
    ///
    /// Panics when the ledger's lock is poisoned.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_next_commit(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.store
            .lock()
            .expect("the ledger is not poisoned")
            .stall_next_commit()
    }

    /// Stops the writer of the next question once its commit has returned, for this host's own
    /// tests.
    ///
    /// Returns the end that says the writer has arrived, and the end that lets it go. The stop
    /// fires once.
    ///
    /// # Panics
    ///
    /// Panics when the ledger's lock is poisoned.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn stall_after_commit(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        std::sync::mpsc::Sender<()>,
    ) {
        self.store
            .lock()
            .expect("the ledger is not poisoned")
            .stall_after_commit()
    }

    /// Takes what a qualified bridge says about the agents in this session.
    ///
    /// From then on a question from a source the bridge describes records the binding revision it
    /// was asked under, and it is invalidated when that binding changes or ends. A ledger without
    /// one keeps every question application-scoped.
    #[must_use]
    pub fn with_agents(mut self, agents: std::sync::Arc<dyn AgentBindings>) -> Self {
        self.agents = Some(agents);
        self
    }

    /// Returns what the bridge says about the agent this source belongs to.
    ///
    /// A source the bridge places under none of its agents asks application-scoped questions, and
    /// so does one whose placement it could not establish: section 11 records an agent binding
    /// only where a bridge supplies one, and without it the question claims no binding at all.
    /// The source is in the session either way; that was settled before this is asked.
    fn agent_of(&self, source: &VerifiedSource) -> Option<AgentBinding> {
        match self.agents.as_ref()?.binding_of(&source.process) {
            AgentPlacement::Bound(binding) => Some(binding),
            AgentPlacement::Unbound | AgentPlacement::Undetermined(_) => None,
        }
    }

    /// Wakes every waiter when a sweep moved something, so a wait on an invalidated or expired
    /// question ends now rather than at its next renewal.
    fn woken_by(&self, expired: &[QuestionEvent]) {
        if !expired.is_empty() {
            self.changed.notify_waiters();
        }
    }

    /// Creates a question for a bound source, or returns the one an exact duplicate created.
    ///
    /// # Errors
    ///
    /// Returns [`QuestionError::Invalid`] when the form breaks the contract,
    /// [`QuestionError::IdConflict`] when the request identifier was reused with a different
    /// payload, and [`QuestionError::Unavailable`] when the ledger cannot be written.
    pub fn create(
        &self,
        source: &VerifiedSource,
        params: &QuestionCreateParams,
        now: Now,
        stamp: OrderStamp,
    ) -> Result<(QuestionCreateResult, Vec<QuestionEvent>)> {
        check_text(params)?;
        let choices = build_choices(params.kind, &params.choices)?;
        let expiry = bounded_expiry(params.requested_expiry_ms.as_ref().copied()).get();
        // Read before the ledger is locked: it walks the process table.
        let binding = self.agent_of(source);
        // The thread the bridge vouches is selected now, as the context this question is asked in.
        // It binds the question only once the bridge reports its request ran in that same thread.
        let origin = binding.and_then(|binding| {
            self.agents
                .as_ref()
                .and_then(|agents| agents.selection(binding.application_instance_id))
        });
        let mut store = self.locked()?;
        let mut events = expiry_events(store.expire_due(now, self.agents.as_deref())?, now);
        let header =
            store.source_header(source, params.agent_name.as_ref().cloned(), binding, now)?;
        let created = store.create(
            source,
            &header,
            binding,
            origin.as_ref(),
            params,
            &choices,
            expiry,
            now,
            stamp,
        )?;
        if !created.deduplicated {
            events.push(QuestionEvent {
                kind: QuestionEventKind::Created,
                question: created.question.clone(),
                pending_since_ms: created.question.created_at_ms,
                recorded_at_ms: now.utc_ms,
            });
        }
        drop(store);
        self.changed.notify_waiters();
        Ok((
            QuestionCreateResult {
                question: created.question,
                caller_token: created.caller_token,
                deduplicated: created.deduplicated,
            },
            events,
        ))
    }

    /// Checks everything a creation can be refused for, before anything durable happens.
    ///
    /// The worker calls this inside the serial path and *before* it commits a dispatch marker. A
    /// refusal recorded after that marker would say the effect might have happened, and for a
    /// malformed form, an unbound caller or a reused request identifier nothing happened at all.
    ///
    /// # Errors
    ///
    /// Returns [`QuestionError::Invalid`] for a form that breaks the contract and
    /// [`QuestionError::IdConflict`] for a request identifier that already carries a different
    /// payload.
    pub fn check_create(
        &self,
        source: &VerifiedSource,
        params: &QuestionCreateParams,
    ) -> Result<()> {
        check_text(params)?;
        let choices = build_choices(params.kind, &params.choices)?;
        self.locked()?
            .check_request(&source.key(), params, &choices)
    }

    /// Checks everything a request to raise a link item can be refused for, before anything
    /// durable happens: the request's form, a changed address under a request identifier already
    /// used, and the session's limits.
    ///
    /// The worker calls this before it commits a dispatch marker, for the reason
    /// [`Self::check_create`] is called there. Every refusal is a fixed sentence that never
    /// repeats the address.
    ///
    /// # Errors
    ///
    /// Returns [`QuestionError::Invalid`] for a form that breaks the contract,
    /// [`QuestionError::IdConflict`] for a request identifier that carries another address, and
    /// [`QuestionError::ItemLimit`] for a limit that holds the request back.
    pub fn check_item_create(
        &self,
        source: &VerifiedSource,
        params: &ItemCreateParams,
        now: Now,
    ) -> Result<()> {
        let address = Self::checked_address(params)?;
        self.locked()?
            .plan_item(&source.key(), &params.request_id, address, now)
            .map(|_| ())
    }

    /// Checks the form of a link item request and returns its address.
    fn checked_address(params: &ItemCreateParams) -> Result<&str> {
        if params.request_id.trim().is_empty() || params.request_id.len() > 256 {
            return Err(QuestionError::InvalidArgument(
                "a request identifier is 1 to 256 bytes of text".to_owned(),
            ));
        }
        if let Some(name) = params.agent_name.as_ref()
            && (name.trim().is_empty() || name.len() > MAX_AGENT_NAME_BYTES)
        {
            return Err(QuestionError::InvalidArgument(format!(
                "an agent label is 1 to {MAX_AGENT_NAME_BYTES} bytes of text"
            )));
        }
        match &params.item {
            ItemInput::Link { address } => {
                check_link_address(address)?;
                Ok(address)
            }
            // A worker that makes a file item replaces this refusal.
            ItemInput::File { .. } => Err(QuestionError::InvalidArgument(
                kr_protocol::offer::HOST_CANNOT_OFFER_FILES.to_owned(),
            )),
        }
    }

    /// Raises a link item for a bound source, or returns the one an exact retry or a repeated
    /// address came to.
    ///
    /// # Errors
    ///
    /// As [`Self::check_item_create`], and [`QuestionError::Unavailable`] when the ledger cannot
    /// be written.
    pub fn create_item(
        &self,
        source: &VerifiedSource,
        params: &ItemCreateParams,
        now: Now,
        stamp: OrderStamp,
    ) -> Result<(ItemCreateResult, Vec<QuestionEvent>)> {
        let address = Self::checked_address(params)?;
        let mut store = self.locked()?;
        let mut events = expiry_events(store.expire_due(now, self.agents.as_deref())?, now);
        let header = store.source_header(source, params.agent_name.as_ref().cloned(), None, now)?;
        let (item, deduplicated) =
            store.create_item(source, &header, &params.request_id, address, now, stamp)?;
        if !deduplicated {
            events.push(QuestionEvent {
                kind: QuestionEventKind::Created,
                question: item.clone(),
                pending_since_ms: item.created_at_ms,
                recorded_at_ms: now.utc_ms,
            });
        }
        drop(store);
        self.changed.notify_waiters();
        Ok((ItemCreateResult { item, deduplicated }, events))
    }

    /// Lets go of every address of a quiet item, as privacy mode turning on does.
    ///
    /// # Errors
    ///
    /// Returns [`QuestionError::Unavailable`] when the ledger's lock is poisoned.
    pub fn purge_item_addresses(&self) -> Result<()> {
        self.locked()?.purge_addresses();
        Ok(())
    }

    /// Ends every open quiet item, as the session's close and privacy mode turning on do, and
    /// lets go of every address.
    ///
    /// # Errors
    ///
    /// Returns [`QuestionError::Unavailable`] when the ledger cannot be written.
    pub fn end_items(&self, now: Now) -> Result<Vec<QuestionEvent>> {
        let mut store = self.locked()?;
        let ended = store.end_items(now)?;
        drop(store);
        let events = expiry_events(ended, now);
        self.woken_by(&events);
        Ok(events)
    }

    /// How many item addresses this ledger holds in memory.
    ///
    /// # Errors
    ///
    /// Returns [`QuestionError::Unavailable`] when the ledger's lock is poisoned.
    pub fn item_addresses_held(&self) -> Result<usize> {
        Ok(self.locked()?.addresses_held())
    }

    /// Checks that a question can still be resolved, and that the answer fits its form.
    ///
    /// Called for the same reason as [`Self::check_create`]: an answer to a question somebody else
    /// has already answered is a refusal, not an uncertain outcome.
    ///
    /// It reads the question as it stands and changes nothing: a question that is due and has not
    /// been swept ([`Self::sweep`]) reads as pending, and whoever must see it expired sweeps first.
    ///
    /// # Errors
    ///
    /// Returns [`QuestionError::Resolved`], [`QuestionError::Expired`],
    /// [`QuestionError::StaleRevision`] or [`QuestionError::Invalid`].
    pub fn check_resolvable(
        &self,
        question_id: kr_protocol::ids::QuestionId,
        expected: kr_protocol::ids::QuestionRevision,
        answer: Option<&QuestionAnswer>,
    ) -> Result<()> {
        self.check_resolvable_reaching(question_id, expected, answer, |_| true)
    }

    /// Checks that a question can still be resolved by a caller whose history reaches it, and that
    /// the answer fits its form.
    ///
    /// What the caller's history reaches is decided first, before anything else about the question
    /// is said: a question the caller's history does
    /// not reach is refused exactly as one this session does not hold is, so the refusal tells it
    /// nothing about the question's state, its revision or its form. What is left is
    /// [`Self::check_resolvable`]'s order, which the answering surfaces rely on: the form, then
    /// whether it has ended, then the revision.
    ///
    /// # Errors
    ///
    /// As [`Self::check_resolvable`], and [`QuestionError::Unknown`] for a question `reaches` does
    /// not admit.
    pub fn check_resolvable_reaching(
        &self,
        question_id: kr_protocol::ids::QuestionId,
        expected: kr_protocol::ids::QuestionRevision,
        answer: Option<&QuestionAnswer>,
        reaches: impl FnOnce(&Question) -> bool,
    ) -> Result<()> {
        let question = self.locked()?.read(question_id)?;
        if !reaches(&question) {
            return Err(crate::questions::error::unknown(question_id));
        }
        if let Some(answer) = answer {
            check_answer(&question, answer)?;
        }
        match question.state {
            QuestionState::Expired => Err(QuestionError::Expired {
                at_ms: question
                    .resolved_at_ms
                    .as_ref()
                    .map_or_else(|| question.expires_at_ms.get(), |at| at.get()),
            }),
            QuestionState::Answered | QuestionState::Cancelled => Err(QuestionError::Resolved {
                state: question.state,
            }),
            QuestionState::Pending if question.revision != expected => {
                Err(QuestionError::StaleRevision {
                    named: expected.get(),
                    current: question.revision.get(),
                })
            }
            QuestionState::Pending => Ok(()),
        }
    }

    /// Checks that the source of this call still owns the question it names.
    ///
    /// # Errors
    ///
    /// Returns [`QuestionError::TokenRejected`] when the token or the application does not match.
    pub fn check_own(
        &self,
        source: &VerifiedSource,
        question_id: kr_protocol::ids::QuestionId,
        caller_token: &kr_protocol::question::CallerToken,
    ) -> Result<()> {
        let store = self.locked()?;
        let row = store.read_row(question_id)?;
        store.check_token(&row, source, caller_token)
    }

    /// Reads one question back to the source that created it.
    ///
    /// # Errors
    ///
    /// Returns [`QuestionError::TokenRejected`] when the token or the application does not match,
    /// and [`QuestionError::Unknown`] when this session has no such question.
    pub fn read_own(
        &self,
        source: &VerifiedSource,
        params: &QuestionReadOwnParams,
        now: Now,
    ) -> Result<(QuestionOwnResult, Vec<QuestionEvent>)> {
        let mut store = self.locked()?;
        let events = expiry_events(store.expire_due(now, self.agents.as_deref())?, now);
        let checked = store.read_row(params.question_id).and_then(|row| {
            store.check_token(&row, source, &params.caller_token)?;
            Ok(row)
        });
        drop(store);
        self.woken_by(&events);
        let row = checked?;
        Ok((
            QuestionOwnResult {
                question: row.question,
            },
            events,
        ))
    }

    /// Cancels a question the source created.
    ///
    /// # Errors
    ///
    /// Returns [`QuestionError::TokenRejected`] when the token or the application does not match,
    /// and [`QuestionError::Resolved`] or [`QuestionError::Expired`] when the question is no
    /// longer pending.
    pub fn cancel_own(
        &self,
        source: &VerifiedSource,
        params: &QuestionCancelOwnParams,
        now: Now,
    ) -> Result<(QuestionOwnResult, Vec<QuestionEvent>)> {
        let mut store = self.locked()?;
        let mut events = expiry_events(store.expire_due(now, self.agents.as_deref())?, now);
        let row = store.read_row(params.question_id)?;
        store.check_token(&row, source, &params.caller_token)?;
        let resolved = store.cancel(params.question_id, row.question.revision, now)?;
        events.push(event(QuestionEventKind::Cancelled, &resolved, now));
        let question = resolved.question;
        drop(store);
        self.changed.notify_waiters();
        Ok((QuestionOwnResult { question }, events))
    }

    /// Raises an alert from a bound source.
    ///
    /// # Errors
    ///
    /// Returns [`QuestionError::InvalidArgument`] when a field is empty or over-long, and
    /// [`QuestionError::IdConflict`] when the de-duplication identifier was reused with different
    /// text.
    pub fn alert(
        &self,
        source: &VerifiedSource,
        params: &AlertCreateParams,
        now: Now,
    ) -> Result<AlertCreateResult> {
        if params.dedup_id.trim().is_empty() || params.dedup_id.len() > 256 {
            return Err(QuestionError::InvalidArgument(
                "a de-duplication identifier is 1 to 256 bytes of text".to_owned(),
            ));
        }
        if params.text.trim().is_empty() || params.text.len() > MAX_ALERT_TEXT_BYTES {
            return Err(QuestionError::InvalidArgument(format!(
                "an alert carries 1 to {MAX_ALERT_TEXT_BYTES} bytes of text"
            )));
        }
        // A label is either absent or something a person can read. Accepting an empty one would
        // make it indistinguishable from an absent one in the de-duplication digest, so two alerts
        // that differ only in that would look like the same alert.
        if let Some(name) = params.agent_name.as_ref()
            && (name.trim().is_empty() || name.len() > MAX_AGENT_NAME_BYTES)
        {
            return Err(QuestionError::InvalidArgument(format!(
                "an agent label is 1 to {MAX_AGENT_NAME_BYTES} bytes of text"
            )));
        }
        let binding = self.agent_of(source);
        let mut store = self.locked()?;
        let header =
            store.source_header(source, params.agent_name.as_ref().cloned(), binding, now)?;
        let (alert, deduplicated) = store.alert(source, &header, params, now)?;
        Ok(AlertCreateResult {
            alert,
            deduplicated,
        })
    }

    /// Whether a question is open: asked, not answered, not cancelled and not expired.
    ///
    /// Expiry is applied first, as it is before every read, so a question whose deadline has passed
    /// or whose asker has gone is not open. Nothing is decoded and nothing is returned about the
    /// questions themselves.
    ///
    /// # Errors
    ///
    /// Returns [`QuestionError::Unavailable`] when the ledger cannot be read.
    pub fn any_open(&self, now: Now) -> Result<bool> {
        let mut store = self.locked()?;
        let events = expiry_events(store.expire_due(now, self.agents.as_deref())?, now);
        let open = store.any_pending();
        drop(store);
        self.woken_by(&events);
        open
    }

    /// Reads the questions an answering actor may see.
    ///
    /// # Errors
    ///
    /// Returns [`QuestionError::Unknown`] when a named question is not this session's.
    pub fn read(
        &self,
        params: &QuestionReadParams,
        now: Now,
        items: ItemReach,
    ) -> Result<(QuestionReadResult, Vec<QuestionEvent>)> {
        let mut store = self.locked()?;
        let events = expiry_events(store.expire_due(now, self.agents.as_deref())?, now);
        let questions = match params.question_id.as_ref() {
            // An item named by a reader that may not see items of its form is answered as an
            // identifier this session does not hold is, word for word.
            Some(question_id) => store.read(*question_id).and_then(|question| {
                if !question.is_shown_with(items) {
                    return Err(crate::questions::error::unknown(*question_id));
                }
                Ok(vec![store.with_address(question)])
            }),
            None => store.list(params.include_resolved).map(|listed| {
                listed
                    .into_iter()
                    .filter(|question| question.is_shown_with(items))
                    .map(|question| store.with_address(question))
                    .collect()
            }),
        };
        drop(store);
        self.woken_by(&events);
        Ok((
            QuestionReadResult {
                questions: questions?,
            },
            events,
        ))
    }

    /// Answers a question on behalf of a verified actor.
    ///
    /// # Errors
    ///
    /// Returns [`QuestionError::Resolved`] when another client answered first,
    /// [`QuestionError::Expired`] when its deadline passed, and [`QuestionError::StaleRevision`]
    /// when the actor answered a revision that is no longer current.
    pub fn answer(
        &self,
        actor_id: &ActorId,
        device_id: Option<DeviceId>,
        params: &QuestionAnswerParams,
        now: Now,
    ) -> Result<(Resolution, Vec<QuestionEvent>)> {
        let mut store = self.locked()?;
        let mut events = expiry_events(store.expire_due(now, self.agents.as_deref())?, now);
        let question = store.read(params.question_id)?;
        check_answer(&question, &params.answer)?;
        let resolved = store.answer(
            params.question_id,
            params.expected_revision,
            &params.answer,
            actor_id,
            device_id,
            now,
        )?;
        events.push(event(QuestionEventKind::Answered, &resolved, now));
        let question = resolved.question;
        drop(store);
        self.changed.notify_waiters();
        Ok((Resolution { question }, events))
    }

    /// Cancels a question from the answering surface.
    ///
    /// # Errors
    ///
    /// As [`Self::answer`].
    pub fn cancel(
        &self,
        params: &QuestionCancelParams,
        now: Now,
    ) -> Result<(Resolution, Vec<QuestionEvent>)> {
        let mut store = self.locked()?;
        let mut events = expiry_events(store.expire_due(now, self.agents.as_deref())?, now);
        let resolved = store.cancel(params.question_id, params.expected_revision, now)?;
        events.push(event(QuestionEventKind::Cancelled, &resolved, now));
        let question = resolved.question;
        drop(store);
        self.changed.notify_waiters();
        Ok((Resolution { question }, events))
    }

    /// Expires whatever is due, and returns the transitions that happened.
    ///
    /// # Errors
    ///
    /// Returns [`QuestionError::Unavailable`] when the ledger cannot be written.
    pub fn sweep(&self, now: Now) -> Result<Vec<QuestionEvent>> {
        let mut store = self.locked()?;
        let events = expiry_events(store.expire_due(now, self.agents.as_deref())?, now);
        drop(store);
        self.woken_by(&events);
        Ok(events)
    }

    /// Returns one question without checking any token, for the answering surface.
    ///
    /// # Errors
    ///
    /// Returns [`QuestionError::Unknown`] when this session has no such question.
    pub fn question(&self, question_id: kr_protocol::ids::QuestionId) -> Result<Question> {
        self.locked()?.read(question_id)
    }

    /// Takes a subscription that will fire on the next change.
    ///
    /// A caller that means to read the state and then wait takes this *first*: a change between
    /// the read and the wait is then delivered to a subscription that already exists, rather than
    /// happening in the gap between them.
    pub fn subscribe(&self) -> impl std::future::Future<Output = ()> + '_ {
        self.changed.notified()
    }

    /// Returns the transitions recorded after this cursor, oldest first.
    ///
    /// This is the feed the attention engine reads. It is durable and sequenced, so a consumer
    /// that restarts resumes from its own cursor rather than from whatever is pending now.
    ///
    /// # Errors
    ///
    /// Returns [`QuestionError::Unavailable`] when the ledger cannot be read.
    pub fn events_since(&self, cursor: u64, limit: usize) -> Result<Vec<(u64, QuestionEvent)>> {
        self.locked()?.events_since(cursor, limit)
    }

    /// Returns the alerts this session has raised, oldest first.
    ///
    /// # Errors
    ///
    /// Returns [`QuestionError::Unavailable`] when the ledger cannot be read.
    pub fn alerts(&self) -> Result<Vec<kr_protocol::question::Alert>> {
        self.locked()?.alerts()
    }

    fn locked(&self) -> Result<std::sync::MutexGuard<'_, Store>> {
        self.store
            .lock()
            .map_err(|_| QuestionError::unavailable("the question ledger is poisoned"))
    }
}

/// Renders a resolution as an attention event.
fn event(kind: QuestionEventKind, resolved: &Resolved, now: Now) -> QuestionEvent {
    QuestionEvent {
        kind,
        question: resolved.question.clone(),
        pending_since_ms: resolved.pending_since_ms,
        recorded_at_ms: now.utc_ms,
    }
}

fn expiry_events(expired: Vec<Resolved>, now: Now) -> Vec<QuestionEvent> {
    expired
        .iter()
        .map(|resolved| event(QuestionEventKind::Expired, resolved, now))
        .collect()
}

/// Returns the answer a question carries, if any.
#[must_use]
pub fn answer_of(question: &Question) -> Option<&QuestionAnswer> {
    question.answer.as_ref().map(|record| &record.answer)
}

#[cfg(test)]
mod tests {
    use kr_protocol::ids::ConnectionId;
    use kr_protocol::question::{QuestionKind, QuestionState};
    use kr_protocol::scalars::{Nullable, TimestampMs, Uuid};

    use super::*;

    fn session() -> SessionId {
        SessionId::new(Uuid::from_bytes([5; 16]))
    }

    /// A source that is this test process, so its questions outlive their creation.
    ///
    /// A question ends with the application that asked it, and a fabricated process is one the
    /// kernel says has already gone.
    fn source() -> VerifiedSource {
        VerifiedSource {
            process: kr_ipc::identity::process_start_identity(std::process::id())
                .expect("this process's start identity"),
            executable: Some("/usr/bin/agent".to_owned()),
            session_member: true,
            ancestry: true,
            launch_channel: false,
            connection_id: ConnectionId::new(Uuid::from_bytes([1; 16])),
        }
    }

    fn now(utc: u64) -> Now {
        Now {
            utc_ms: TimestampMs::new(utc),
            boot_ms: utc,
        }
    }

    fn questions() -> Questions {
        Questions::open(None, session(), SessionEpoch::V1).expect("a ledger")
    }

    fn select_params() -> QuestionCreateParams {
        QuestionCreateParams {
            session_id: session(),
            request_id: "r-1".to_owned(),
            agent_name: Nullable::some("an agent".to_owned()),
            context: "two ways to do it".to_owned(),
            question: "which one?".to_owned(),
            kind: QuestionKind::Select,
            choices: vec![
                kr_protocol::question::QuestionChoice {
                    choice_id: "left".to_owned(),
                    label: "Left".to_owned(),
                },
                kr_protocol::question::QuestionChoice {
                    choice_id: "right".to_owned(),
                    label: "Right".to_owned(),
                },
            ],
            requested_expiry_ms: Nullable::null(),
            wait_ms: Nullable::null(),
        }
    }

    #[test]
    fn a_created_question_emits_one_event_and_a_duplicate_emits_none() {
        let questions = questions();
        let (first, events) = questions
            .create(
                &source(),
                &select_params(),
                now(1_000),
                crate::testing::order_stamp(0),
            )
            .expect("created");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, QuestionEventKind::Created);
        assert_eq!(events[0].pending_since_ms, TimestampMs::new(1_000));
        let (second, events) = questions
            .create(
                &source(),
                &select_params(),
                now(2_000),
                crate::testing::order_stamp(0),
            )
            .expect("deduplicated");
        assert!(events.is_empty());
        assert!(second.deduplicated);
        assert_eq!(first.question.question_id, second.question.question_id);
    }

    #[test]
    fn a_select_always_offers_the_free_text_option() {
        let questions = questions();
        let (created, _) = questions
            .create(
                &source(),
                &select_params(),
                now(1_000),
                crate::testing::order_stamp(0),
            )
            .expect("created");
        let identifiers: Vec<&str> = created
            .question
            .choices
            .iter()
            .map(|choice| choice.choice_id.as_str())
            .collect();
        assert_eq!(
            identifiers,
            vec![
                "left",
                "right",
                kr_protocol::question::SOMETHING_ELSE_CHOICE
            ]
        );
    }

    #[test]
    fn a_free_text_answer_reaches_the_source_as_free_text() {
        let questions = questions();
        let (created, _) = questions
            .create(
                &source(),
                &select_params(),
                now(1_000),
                crate::testing::order_stamp(0),
            )
            .expect("created");
        let (answered, events) = questions
            .answer(
                &ActorId::new("local:501").expect("a principal"),
                None,
                &QuestionAnswerParams {
                    session_id: session(),
                    question_id: created.question.question_id,
                    expected_revision: created.question.revision,
                    answer: QuestionAnswer::Other {
                        text: "a third way".to_owned(),
                    },
                },
                now(2_000),
            )
            .expect("answered");
        assert_eq!(answered.question.state, QuestionState::Answered);
        assert_eq!(
            events.last().expect("an event").kind,
            QuestionEventKind::Answered
        );
        let (own, _) = questions
            .read_own(
                &source(),
                &QuestionReadOwnParams {
                    session_id: session(),
                    question_id: created.question.question_id,
                    caller_token: created.caller_token,
                    wait_ms: Nullable::null(),
                },
                now(2_100),
            )
            .expect("read");
        assert_eq!(
            answer_of(&own.question),
            Some(&QuestionAnswer::Other {
                text: "a third way".to_owned()
            })
        );
    }

    #[test]
    fn an_answer_for_the_wrong_form_is_refused_before_anything_changes() {
        let questions = questions();
        let (created, _) = questions
            .create(
                &source(),
                &select_params(),
                now(1_000),
                crate::testing::order_stamp(0),
            )
            .expect("created");
        let error = questions
            .answer(
                &ActorId::new("local:501").expect("a principal"),
                None,
                &QuestionAnswerParams {
                    session_id: session(),
                    question_id: created.question.question_id,
                    expected_revision: created.question.revision,
                    answer: QuestionAnswer::Decision { decided: true },
                },
                now(2_000),
            )
            .expect_err("refused");
        assert_eq!(error.code(), kr_protocol::error::ErrorCode::InvalidArgument);
        assert_eq!(
            questions
                .question(created.question.question_id)
                .expect("still there")
                .state,
            QuestionState::Pending
        );
    }

    #[test]
    fn an_expiry_reaches_the_feed_even_when_the_read_that_found_it_fails() {
        let questions = questions();
        // A source the kernel says has already gone, so its question expires with its binding.
        let gone = VerifiedSource {
            process: kr_protocol::identity::ProcessStartIdentity::new(
                7,
                kr_protocol::identity::ProcessStartSource::LinuxProcStat,
                11,
            ),
            executable: None,
            session_member: true,
            ancestry: false,
            launch_channel: false,
            connection_id: ConnectionId::new(Uuid::from_bytes([9; 16])),
        };
        questions
            .create(
                &gone,
                &select_params(),
                now(1_000),
                crate::testing::order_stamp(0),
            )
            .expect("created");
        // A read for a question that does not exist. It expires what is due on its way in and then
        // fails, and the transition it made has to survive that failure.
        let error = questions
            .read_own(
                &gone,
                &QuestionReadOwnParams {
                    session_id: session(),
                    question_id: kr_protocol::ids::QuestionId::new(Uuid::from_bytes([8; 16])),
                    caller_token: kr_protocol::question::CallerToken::new(vec![0; 32]),
                    wait_ms: Nullable::null(),
                },
                now(2_000),
            )
            .expect_err("no such question");
        assert_eq!(
            error.code(),
            kr_protocol::error::ErrorCode::PermissionDenied
        );
        let events = questions.events_since(0, 16).expect("the feed");
        assert!(
            events
                .iter()
                .any(|(_, event)| event.kind == QuestionEventKind::Expired),
            "the expiry is in the feed: {events:?}"
        );
    }

    #[test]
    fn every_transition_reaches_the_feed_in_order() {
        let questions = questions();
        let (created, _) = questions
            .create(
                &source(),
                &select_params(),
                now(1_000),
                crate::testing::order_stamp(0),
            )
            .expect("created");
        questions
            .answer(
                &ActorId::new("local:501").expect("a principal"),
                None,
                &QuestionAnswerParams {
                    session_id: session(),
                    question_id: created.question.question_id,
                    expected_revision: created.question.revision,
                    answer: QuestionAnswer::Choice {
                        choice_id: "left".to_owned(),
                    },
                },
                now(2_000),
            )
            .expect("answered");
        let events = questions.events_since(0, 16).expect("the feed");
        let kinds: Vec<QuestionEventKind> = events.iter().map(|(_, event)| event.kind).collect();
        assert_eq!(
            kinds,
            vec![QuestionEventKind::Created, QuestionEventKind::Answered]
        );
        // The idle reminder measures from the moment the question became pending, and every event
        // carries it.
        assert!(
            events
                .iter()
                .all(|(_, event)| event.pending_since_ms == TimestampMs::new(1_000))
        );
        let after_first = events[0].0;
        assert_eq!(
            questions
                .events_since(after_first, 16)
                .expect("the feed")
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn a_wait_ends_when_a_question_is_answered() {
        let questions = std::sync::Arc::new(questions());
        let (created, _) = questions
            .create(
                &source(),
                &select_params(),
                now(1_000),
                crate::testing::order_stamp(0),
            )
            .expect("created");
        let waiting = std::sync::Arc::clone(&questions);
        let waiter = tokio::spawn(async move {
            let _ =
                tokio::time::timeout(std::time::Duration::from_secs(10), waiting.subscribe()).await;
        });
        // Give the waiter a turn to register before the answer wakes it.
        tokio::task::yield_now().await;
        questions
            .answer(
                &ActorId::new("local:501").expect("a principal"),
                None,
                &QuestionAnswerParams {
                    session_id: session(),
                    question_id: created.question.question_id,
                    expected_revision: created.question.revision,
                    answer: QuestionAnswer::Choice {
                        choice_id: "left".to_owned(),
                    },
                },
                now(2_000),
            )
            .expect("answered");
        tokio::time::timeout(std::time::Duration::from_secs(5), waiter)
            .await
            .expect("the wait ended")
            .expect("the waiter finished");
    }
}
