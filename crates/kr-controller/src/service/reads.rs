//! Reading sessions: the list, a read, and what a closed session left behind.

use std::sync::Arc;

use kr_protocol::envelope::{ControlFrame, ParamsValue, Request};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::identity::WorkerProfile;
use kr_protocol::ids::{ActorId, EnvironmentId, SessionId};
use kr_protocol::method::Method;
use kr_protocol::scalars::{Nullable, TimestampMs, U64};
use kr_protocol::session::{
    ClosureRecord, SessionListParams, SessionListResult, SessionReadParams, SessionReadResult,
    SessionState, SessionSummary,
};

use crate::directory::KnownWorker;
use crate::error::{ControllerError, Result};
use crate::privacy::Published;
use crate::registry::LaunchPhase;

use super::routes::is_owners_own_socket;
use super::workers::{READ_LINK_BOUND, UNACCOUNTED_WORKER};
use super::{Controller, encode, parse};

impl Controller {
    /// No guard crosses the worker exchange. If a change holds the state, the
    /// session is still readable without its command and foreground name.
    fn session_privacy(&self) -> Option<Published> {
        self.privacy
            .state()
            .try_reading()
            .map(|read| read.published())
    }

    /// Acknowledgement after the request could refer to cleanup that overtook the reply.
    async fn worker_is_current(&self, worker: &KnownWorker, decided: Option<Published>) -> bool {
        let Some(state) = decided else { return false };
        if state.generation == kr_worker::privacy::PrivacyGeneration::INITIAL {
            return !state.private;
        }
        let privacy = Arc::clone(&self.privacy);
        let session = worker.descriptor.session_id;
        tokio::task::spawn_blocking(move || privacy.worker_applied(session, state))
            .await
            .unwrap_or(false)
    }

    /// Earlier workers can reuse a script name even after acknowledging cleanup.
    /// Once privacy has changed, require this exact build (including its commit)
    /// and protocol level before trusting the worker's distinction between a
    /// command and an image. Remove the build check when all such workers have ended.
    fn can_name_application(&self, worker: &KnownWorker, decided: Option<Published>) -> bool {
        decided.is_some_and(|state| {
            state.generation == kr_worker::privacy::PrivacyGeneration::INITIAL
                || (worker.level == kr_protocol::retained::Level::this()
                    && worker
                        .release
                        .as_ref()
                        .is_some_and(|release| release.as_str() == self.release))
        })
    }

    pub(super) async fn session_list(
        self: &Arc<Self>,
        params: &ParamsValue,
    ) -> Result<ParamsValue> {
        let params: SessionListParams = parse(params)?;
        let decided = self.session_privacy();
        // Any worker that has started answering since the last attempt rejoins the directory here,
        // so a list is the current picture rather than the picture at startup. A claim this daemon
        // could not resolve when it started is looked at again for the same reason.
        let _ = self.recover_claims().await;
        let _ = self.recover_workers().await;
        let mut sessions = Listed::default();
        // The sessions the pass over the workers has settled, whether it listed them or not: a
        // session whose worker said it is closed is not one this daemon lists as live because its
        // closure is not recorded yet, and one whose closure is recorded is the closed pass's.
        let mut settled = std::collections::BTreeSet::new();
        let workers: Vec<KnownWorker> = self.directory.lock().await.iter().cloned().collect();
        for worker in workers {
            let session_id = worker.descriptor.session_id;
            // A worker that is connected and does not answer holds the list for one read bound, and
            // no longer: every other session is listed whatever it does. The read goes over the
            // daemon's read link, which no exchange of the authority link holds up, so the bound
            // is the worker's own wait and not a turn behind a close.
            let may_name = self.can_name_application(&worker, decided)
                && self.worker_is_current(&worker, decided).await;
            let session = match self.read_over_the_read_link(&worker, READ_LINK_BOUND).await {
                Ok(mut read) => {
                    if !may_name {
                        read.session.application = None;
                    }
                    settled.insert(session_id);
                    Some(read.session)
                }
                // As for a read, and in the same order: a session whose closure is recorded is
                // listed with the closed sessions below, and one whose worker is on its way out is
                // listed as this daemon last knew it. Short of either, the worker cannot be
                // reached and nothing says its session has ended, so the session is not settled
                // here: it is listed below from what this daemon holds of it.
                Err(_) => match self.reconcile(session_id).await {
                    Ok(Some(_)) => {
                        settled.insert(session_id);
                        None
                    }
                    Ok(None) => {
                        let ending = self.directory.lock().await.ending(session_id);
                        let recorded = self.registry.lock().await.closure(session_id);
                        match (recorded, ending) {
                            (Ok(None), Some(read)) => {
                                settled.insert(session_id);
                                Some(read.session)
                            }
                            _ => None,
                        }
                    }
                    Err(_) => None,
                },
            };
            // A session that has closed is listed only where closed sessions were asked for,
            // whether its worker said so or this daemon's record did.
            if let Some(session) = session
                && (params.include_closed || session.state != SessionState::Closed)
            {
                sessions.describe(session);
            }
        }
        for session in self.unresolved_sessions(&settled).await? {
            sessions.describe_unless_described(session);
        }
        // The closed sessions last: a session whose closure was recorded while this list was being
        // made is described from its closure, whatever the passes before it said of it.
        if params.include_closed {
            let mut closed = Vec::new();
            let registry = self.registry.lock().await;
            for reservation in registry.closed_reservations()? {
                if let Some(closure) = registry.closure(reservation.session_id)? {
                    closed.push((closure, reservation.display_number));
                }
            }
            drop(registry);
            for (closure, display_number) in closed {
                // A closure recorded after a worker described the session as it was is the later
                // word on it.
                sessions.describe(self.closed_session(&closure, display_number).await);
            }
        }
        let mut sessions = sessions.into_sorted();
        if self.session_privacy() != decided {
            for session in &mut sessions {
                session.application = None;
            }
        }
        encode(&SessionListResult { sessions })
    }

    pub(super) async fn session_read(
        self: &Arc<Self>,
        params: &ParamsValue,
    ) -> Result<ParamsValue> {
        self.session_read_within(params, READ_LINK_BOUND).await
    }

    /// Reads one session as [`Self::session_read`] does, giving its worker `patience` to answer.
    /// The bound is inside the read, where the read link is given up with it
    /// ([`Self::read_over_the_read_link`]).
    pub(super) async fn session_read_within(
        self: &Arc<Self>,
        params: &ParamsValue,
        patience: std::time::Duration,
    ) -> Result<ParamsValue> {
        let params: SessionReadParams = parse(params)?;
        let decided = self.session_privacy();
        // A worker that did not answer at startup is not gone; it was busy, or it started slowly.
        // Trying again here is what keeps a session readable without another daemon restart.
        if self.directory.lock().await.get(params.session_id).is_none() {
            // This session's own claim, and the reason when it cannot be resolved: a caller that
            // named one session is owed that rather than "no such session".
            self.recover_claim_for(params.session_id).await?;
            let _ = self.recover_workers().await;
        }
        let worker = self.directory.lock().await.get(params.session_id).cloned();
        if let Some(worker) = worker {
            let applied = self.worker_is_current(&worker, decided).await;
            match self.read_over_the_read_link(&worker, patience).await {
                Ok(mut read) => {
                    let current = applied && self.session_privacy() == decided;
                    if !current || !self.can_name_application(&worker, decided) {
                        read.session.application = None;
                    }
                    if !current || decided.is_some_and(|state| state.private) {
                        read.last_command_block = Nullable::null();
                    }
                    return encode(&SessionReadResult {
                        session: read.session,
                        endpoint: Nullable::some(worker.endpoint.as_text()),
                        launch_profile: read.launch_profile,
                        last_command_block: read.last_command_block,
                        outstanding_launches: read.outstanding_launches,
                        metrics: None,
                        held: read.held,
                    });
                }
                // A worker that cannot be reached is not necessarily gone. Reconciliation asks the
                // kernel; only a confirmed death produces a closure record.
                //
                // Short of that, the session is answered from this daemon's own record rather than
                // with the failed connection. A worker that has finished its closure stops
                // answering before the kernel says it has ended, and a read that meets it on its
                // way out is owed the session's state: its closure where one was recorded
                // meanwhile, by the close's watcher or another path, and otherwise the session
                // closing (`Directory::ending`). Only where this daemon has no word of an end is
                // there nothing to answer with, and that read is refused as one to try again.
                //
                // The directory is asked before the registry. A closure is written to the registry
                // before its worker leaves the directory, so a worker found gone from the
                // directory has its closure in the registry by the time the registry is asked, and
                // the closure is the answer wherever there is one.
                Err(error) => {
                    if self.reconcile(params.session_id).await?.is_none() {
                        #[cfg(test)]
                        self.before_the_record.wait().await;
                        let ending = self.directory.lock().await.ending(params.session_id);
                        let recorded = self.registry.lock().await.closure(params.session_id)?;
                        if recorded.is_none() {
                            return match ending {
                                Some(read) => encode(&read),
                                None => Err(error),
                            };
                        }
                    }
                }
            }
        }
        // A closed session answers with its record. It never starts anything.
        let registry = self.registry.lock().await;
        let closure = registry.closure(params.session_id)?;
        // The reservation row outlives the worker row, so a closed session keeps the number it was
        // listed under.
        let display = registry
            .reservation_for_session(params.session_id)?
            .map(|reservation| reservation.display_number);
        drop(registry);
        match closure {
            Some(closure) => {
                let display = display.unwrap_or(kr_protocol::session::DisplayNumber::new(0));
                encode(&SessionReadResult {
                    session: self.closed_session(&closure, display).await,
                    endpoint: Nullable::null(),
                    launch_profile: Nullable::null(),
                    last_command_block: Nullable::null(),
                    outstanding_launches: Nullable::null(),
                    metrics: None,
                    held: false,
                })
            }
            None => Err(ControllerError::UnknownSession {
                session: params.session_id.to_string(),
            }),
        }
    }

    /// Builds the replacement from exactly what the caller may see. For a device
    /// this is the result after the session selector and history bound were applied.
    pub(super) fn withheld_session(
        method: Method,
        value: &ParamsValue,
    ) -> Result<Option<ParamsValue>> {
        match method {
            Method::SessionRead => {
                let mut read: SessionReadResult = parse(value)?;
                if read.session.application.take().is_none()
                    && !read.last_command_block.is_present()
                {
                    return Ok(None);
                }
                read.last_command_block = Nullable::null();
                encode(&read).map(Some)
            }
            Method::SessionList => {
                let mut list: SessionListResult = parse(value)?;
                if !list
                    .sessions
                    .iter()
                    .any(|session| session.application.is_some())
                {
                    return Ok(None);
                }
                for session in &mut list.sessions {
                    session.application = None;
                }
                encode(&list).map(Some)
            }
            Method::SessionOpen => {
                let mut opened: kr_protocol::session::SessionOpenResult = parse(value)?;
                if let kr_protocol::session::SessionOpenResult::InForce { session, .. } =
                    &mut opened
                    && let Some(summary) = session.0.as_mut()
                    && summary.application.take().is_some()
                {
                    return encode(&opened).map(Some);
                }
                Ok(None)
            }
            _ => unreachable!("only a session reply can carry this summary"),
        }
    }

    pub(super) async fn session_released(
        self: &Arc<Self>,
        method: Method,
        params: &ParamsValue,
    ) -> Result<crate::attention::Read> {
        use crate::attention::{Generated, Read, Ticket};
        let state = self.privacy.state();
        let decided = self.session_privacy();
        let value = match method {
            Method::SessionRead => self.session_read(params).await?,
            Method::SessionList => self.session_list(params).await?,
            _ => unreachable!("a local session read or list"),
        };
        let Some(withheld) = Self::withheld_session(method, &value)? else {
            return Ok(Read::plain(value));
        };
        let Some(decided) = decided else {
            return Ok(Read::plain(withheld));
        };
        Ok(Read::with(
            value,
            withheld,
            Ticket::of_generated(Generated::read_under(state, decided)),
        ))
    }

    /// Serves `session.processes`: the processes the session's worker had recorded, each read
    /// against the operating system. The record is read from the worker's journal while the worker
    /// runs, read-only; see [`crate::processes`] for why that is safe.
    ///
    /// # Errors
    ///
    /// Returns `UNKNOWN_SESSION` for a session this daemon does not know, `SESSION_CLOSED` for one
    /// that has closed, and the refusals of [`crate::processes::session_processes`].
    pub(super) async fn session_processes(
        self: &Arc<Self>,
        params: &ParamsValue,
    ) -> Result<ParamsValue> {
        let params: kr_protocol::session_processes::SessionProcessesParams = parse(params)?;
        let session_id = params.session_id;
        let summary = self.session_summary(session_id).await?;
        if summary.state == SessionState::Closed {
            return Err(ControllerError::SessionClosed {
                session: session_id.to_string(),
            });
        }
        let paths = self.paths.clone();
        let view = tokio::task::spawn_blocking(move || {
            crate::processes::session_processes(&paths, session_id)
        })
        .await
        .map_err(|error| ControllerError::InvalidArgument(error.to_string()))??;
        encode(&view)
    }

    /// Serves one page of a closed session's retained output.
    ///
    /// KR-ACC-029: a history request never creates a worker. A session whose worker is alive is
    /// refused here with the endpoint to ask, because that worker owns its own spool and reading
    /// it from outside would be a second reader of a store that is still being written.
    pub(super) async fn archive_history_page(
        self: &Arc<Self>,
        params: &ParamsValue,
    ) -> Result<ParamsValue> {
        let params: kr_protocol::recovery::HistoryPageParams = parse(params)?;
        self.refuse_if_live(params.session_id).await?;
        self.refuse_while_cleanup_is_owed(params.session_id).await?;
        let page = self.archive().history_page(
            params.session_id,
            params.from_cursor.get(),
            params.max_bytes.get(),
        )?;
        encode(&page)
    }

    /// Serves when a closed session's retained output was produced, between two cursors.
    ///
    /// The index is a file the session's worker left, read like the spool: a session whose worker
    /// is alive is refused, and nothing is created. A session with no index, or one this host
    /// cannot read, is answered with no intervals and the reason, so that a reader says its output
    /// carries no time rather than giving it one.
    pub(super) async fn archive_history_times(
        self: &Arc<Self>,
        params: &ParamsValue,
    ) -> Result<ParamsValue> {
        let params: kr_protocol::recovery::HistoryTimesParams = parse(params)?;
        self.refuse_if_live(params.session_id).await?;
        self.refuse_while_cleanup_is_owed(params.session_id).await?;
        let archive = self.archive();
        let (from, to) = (params.from_cursor.get(), params.to_cursor.get());
        let read = tokio::task::spawn_blocking(move || {
            archive.history_times(
                params.session_id,
                from,
                to,
                usize::try_from(kr_protocol::recovery::MAX_HISTORY_TIMES).unwrap_or(usize::MAX),
            )
        })
        .await
        .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
        let answer = match read {
            Ok(times) => kr_protocol::recovery::HistoryTimesResult {
                intervals: times
                    .marks
                    .iter()
                    .map(|mark| kr_protocol::recovery::OutputTime {
                        from_cursor: U64::new(mark.from),
                        to_cursor: U64::new(mark.to),
                        at_ms: TimestampMs::new(mark.at_ms),
                        proven: mark.proven,
                    })
                    .collect(),
                next_cursor: U64::new(times.next_cursor),
                complete: times.complete,
                unavailable: Nullable::null(),
            },
            Err(why) => kr_protocol::recovery::HistoryTimesResult {
                intervals: Vec::new(),
                next_cursor: U64::new(to),
                complete: true,
                unavailable: Nullable::some(why.describe()),
            },
        };
        encode(&answer)
    }

    /// Answers `action.read` for a catalogue action this actor performed, where there is one.
    ///
    /// `None` is a request this does not answer: one that names a session, or an action the
    /// catalogue holds no receipt for.
    pub(super) async fn host_action_read(
        self: &Arc<Self>,
        actor_id: &ActorId,
        request: &Request,
    ) -> Option<ControlFrame> {
        let params: kr_protocol::receipt::ActionReadParams = request.params.to_typed().ok()?;
        if params.session_id.is_some() {
            return None;
        }
        match self.catalogue.action_read(actor_id, params.action_id).await {
            Ok(Some(read)) => Some(crate::catalogue::frame(
                request.request_id,
                ParamsValue::from_typed(&read).map_err(|error| {
                    ProtocolError::new(ErrorCode::StorageUnavailable, error.to_string())
                }),
            )),
            Ok(None) => None,
            Err(error) => Some(crate::catalogue::frame(request.request_id, Err(error))),
        }
    }

    /// Serves one retained receipt of a closed session, as `owner` says its reader may be shown it:
    /// whole to the owner at this machine, and as the state of the action alone to anybody else.
    pub(super) async fn archive_action_read(
        self: &Arc<Self>,
        actor_id: &ActorId,
        params: &ParamsValue,
        owner: bool,
    ) -> Result<ParamsValue> {
        let params: kr_protocol::receipt::ActionReadParams = parse(params)?;
        let Some(session_id) = params.session_id else {
            return Err(ControllerError::InvalidArgument(
                "a receipt this daemon serves belongs to a session, which this request does not \
                 name"
                    .to_owned(),
            ));
        };
        self.refuse_if_live(session_id).await?;
        self.refuse_while_cleanup_is_owed(session_id).await?;
        let read = self
            .archive()
            .receipt(session_id, actor_id, params.action_id, owner)?;
        encode(&read)
    }

    /// Serves a read of a closed session's retained content as an answer that is released under
    /// the privacy state it was read under.
    ///
    /// The read is the archive's, with its own refusals. What it carries is output or the content
    /// of a receipt, which privacy mode removes, so the answer leaves only while privacy mode
    /// stands as it did when the read began: if it is turned on between the read and the write,
    /// the answer that is written is the same with its content withheld, a range the reader is
    /// told is gone. The state is taken before the archive is read.
    pub(super) async fn archive_read_released(
        self: &Arc<Self>,
        actor_id: &ActorId,
        request: &Request,
        method: kr_protocol::method::Method,
    ) -> crate::attention::Released {
        let state = self.privacy.state().clone();
        let decided = state.now();
        let read: Result<(ParamsValue, ParamsValue)> = async {
            match method {
                Method::HistoryPage => {
                    let value = self.archive_history_page(&request.params).await?;
                    let page: kr_protocol::recovery::HistoryPageResult = value
                        .to_typed()
                        .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
                    Ok((value, encode(&withheld_page(&page))?))
                }
                Method::HistoryTimes => {
                    let value = self.archive_history_times(&request.params).await?;
                    let times: kr_protocol::recovery::HistoryTimesResult = value
                        .to_typed()
                        .map_err(|error| ControllerError::InvalidArgument(error.to_string()))?;
                    Ok((value, encode(&withheld_times(&times))?))
                }
                _ => {
                    let params: kr_protocol::receipt::ActionReadParams = parse(&request.params)?;
                    let session_id = params.session_id.ok_or_else(|| {
                        ControllerError::InvalidArgument(
                            "a receipt this daemon serves belongs to a session, which this \
                             request does not name"
                                .to_owned(),
                        )
                    })?;
                    self.refuse_if_live(session_id).await?;
                    self.refuse_while_cleanup_is_owed(session_id).await?;
                    let owner = is_owners_own_socket(actor_id);
                    let (whole, withheld) = self.archive().receipt_and_its_withheld(
                        session_id,
                        actor_id,
                        params.action_id,
                    )?;
                    let shown = if owner {
                        whole
                    } else {
                        self.archive()
                            .receipt(session_id, actor_id, params.action_id, false)?
                    };
                    Ok((encode(&shown)?, encode(&withheld)?))
                }
            }
        }
        .await;
        match read {
            Ok((value, withheld)) => crate::attention::Released::of(
                request.request_id,
                Ok(crate::attention::Read::with(
                    value,
                    withheld,
                    crate::attention::Ticket::of_generated(
                        crate::attention::Generated::read_under(state, decided),
                    ),
                )),
            ),
            Err(error) => {
                crate::attention::Released::of(request.request_id, Err(error.to_protocol_error()))
            }
        }
    }

    /// Refuses a read of what a closed session retained while privacy mode's cleanup of it is
    /// owed: the content is on the disk until the archive has removed it, and is not served.
    ///
    /// # Errors
    ///
    /// Returns a refusal naming the session, with the code of a resource that is not there to be
    /// read yet.
    pub(super) async fn refuse_while_cleanup_is_owed(
        self: &Arc<Self>,
        session_id: SessionId,
    ) -> Result<()> {
        let privacy = Arc::clone(&self.privacy);
        let owed = tokio::task::spawn_blocking(move || privacy.owes_cleanup(session_id))
            .await
            .map_err(|_| ControllerError::RegistryUnavailable {
                detail: "privacy mode's record could not be read".to_owned(),
            })?;
        if owed {
            return Err(ControllerError::Refused {
                code: ErrorCode::ResourceUnavailable,
                detail: format!(
                    "privacy mode's cleanup of session {session_id} is not finished, so what it \
                     retained is not served"
                ),
            });
        }
        Ok(())
    }

    /// Refuses a read of a session whose worker this daemon has not confirmed gone.
    ///
    /// Four things can say so, and a closure erases two of them: writing it removes the
    /// registry's worker row and retires the published descriptor. The closure carries a third
    /// itself: a session closed without a confirmed death lists its worker as a surviving
    /// resource rather than a terminated one. The fourth is the process the session's launch ran,
    /// which the reservation names and which is the worker until the kernel says it ended. These
    /// are what this reads once the row and the descriptor are gone.
    ///
    /// # Errors
    ///
    /// Returns an invalid-argument refusal naming what this host has not established.
    pub(super) async fn refuse_if_live(self: &Arc<Self>, session_id: SessionId) -> Result<()> {
        if self.a_worker_may_still_own(session_id).await? {
            return Err(ControllerError::InvalidArgument(format!(
                "session {session_id} has a worker this daemon has not confirmed ended"
            )));
        }
        Ok(())
    }

    /// Returns whether anything this host can read says the session's worker may still be there.
    ///
    /// This is the one question every archive read and every migration asks; `session.processes`
    /// reads a live worker's record of its processes, read-only, and does not ask it. It is deliberately
    /// pessimistic: a query the platform declines establishes nothing, and nothing is the answer
    /// that keeps a store shut.
    async fn a_worker_may_still_own(self: &Arc<Self>, session_id: SessionId) -> Result<bool> {
        let (row, closure, reservation) = {
            let registry = self.registry.lock().await;
            // A registry this host cannot read answers nothing, and nothing is not "no worker".
            // Every read is propagated rather than flattened away, because the caller refusing
            // with the registry's own error is the safe end of that.
            let row = registry
                .workers()?
                .into_iter()
                .find(|row| row.session_id == session_id);
            (
                row,
                registry.closure(session_id)?,
                registry.reservation_for_session(session_id)?,
            )
        };
        Ok(self.worker_may_remain(
            session_id,
            row.as_ref(),
            closure.as_ref(),
            reservation.as_ref(),
        ))
    }

    /// Whether anything this host holds says the worker of a session may still be there, given the
    /// registry's worker row, closure and reservation for it.
    ///
    /// The registry's row names a process the kernel has not said ended; the closure lists a worker
    /// it never saw end; the reservation names the process the launch ran, which is the worker
    /// until the kernel says it ended; or the published descriptor names one. Each is evidence, and
    /// a closure erases the row and the descriptor, so the answer is only as good as all four being
    /// asked. A collection asks it with the session's recovery lock held.
    pub(crate) fn worker_may_remain(
        &self,
        session_id: SessionId,
        row: Option<&crate::registry::WorkerRecord>,
        closure: Option<&ClosureRecord>,
        reservation: Option<&crate::registry::Reservation>,
    ) -> bool {
        if let Some(row) = row
            && !matches!(
                kr_ipc::identity::process_state(&row.process_identity),
                kr_ipc::identity::ProcessState::Ended
            )
        {
            return true;
        }
        // A worker hands its closure over before it exits, and the closure erases its registry
        // row and its descriptor. The reservation still names the process the launch ran, and that
        // process is the worker until the kernel says it ended: until then the worker may still
        // write the stores a collection or a migration would open.
        let launched = reservation.and_then(|reservation| reservation.launcher_identity.as_ref());
        let launch_ended = launched.is_some_and(|launched| {
            matches!(
                kr_ipc::identity::process_state(launched),
                kr_ipc::identity::ProcessState::Ended
            )
        });
        // A closure that lists a worker it never saw end is a claim made when the session closed,
        // and the kernel's later answer about the process the launch ran is the proof that the
        // claim no longer holds. The offline import asks the same question of the same proof.
        if let Some(closure) = closure
            && crate::archive::closure_leaves_a_worker(closure, launched)
        {
            return true;
        }
        if launched.is_some() && !launch_ended {
            return true;
        }
        self.archive().a_worker_may_still_own(session_id)
    }

    /// The question [`Self::worker_may_remain`] asks, as the archive of this daemon asks it before a
    /// migration, and without waiting for the registry: a registry that is busy or cannot be read
    /// answers that a worker may remain, and the migration is made on a later look.
    pub(crate) fn asker_of_a_worker_that_may_remain(
        &self,
    ) -> impl Fn(SessionId) -> bool + Send + Sync + 'static {
        let daemon = self.me.clone();
        move |session_id| {
            daemon
                .upgrade()
                .is_none_or(|daemon| daemon.a_worker_may_remain_without_waiting(session_id))
        }
    }

    fn a_worker_may_remain_without_waiting(&self, session_id: SessionId) -> bool {
        let Ok(registry) = self.registry.try_lock() else {
            return true;
        };
        let asked = (|| -> Result<_> {
            let row = registry
                .workers()?
                .into_iter()
                .find(|row| row.session_id == session_id);
            Ok((
                row,
                registry.closure(session_id)?,
                registry.reservation_for_session(session_id)?,
            ))
        })();
        drop(registry);
        match asked {
            Ok((row, closure, reservation)) => self.worker_may_remain(
                session_id,
                row.as_ref(),
                closure.as_ref(),
                reservation.as_ref(),
            ),
            Err(_) => true,
        }
    }

    /// Reads what one session left behind, with the registry's own record beside it.
    ///
    /// A crashed worker never wrote its own closure and the record this host wrote for it is in
    /// the registry, so the archive is given it rather than left to report a closure as missing
    /// that this host is holding.
    ///
    /// # Errors
    ///
    /// Returns the registry's refusal, or the archive's.
    #[cfg(any(test, feature = "testing"))]
    pub async fn session_archive(
        self: &Arc<Self>,
        session_id: SessionId,
    ) -> Result<crate::archive::Archive> {
        // The same question every archive read asks first. A session whose registry record names
        // a process this daemon has not seen end is refused here rather than read from: the
        // worker owns its own stores while it is alive, and a closure written over a death this
        // host could not confirm is not a licence to open them. (The one read of a live worker's
        // store this daemon makes is its record of the processes it owns: `crate::processes`.)
        self.refuse_if_live(session_id).await?;
        let recorded = self.registry.lock().await.closure(session_id)?;
        self.archive().archive_beside(session_id, recorded)
    }

    /// Reads the closure a worker wrote for itself, when one survived it.
    ///
    /// The caller holds the session's ownership, which brought the store forward and kept every
    /// other writer off it: nothing here opens a journal that is not owned.
    pub(super) fn recovered_closure(&self, session_id: SessionId) -> Option<ClosureRecord> {
        let path = self.paths.journal_database(session_id);
        let journal = kr_worker::journal::Journal::open_read_only(&path).ok()?;
        journal.read_closure(session_id).ok().flatten()
    }

    /// Reads the session a worker described, when its journal survived it, and says whether the
    /// journal is there and gave no summary.
    fn recovered_summary(&self, session_id: SessionId) -> (Option<SessionSummary>, bool) {
        // A session that closed before this build shipped wrote an earlier schema. The archive
        // brings such a store forward once, under this daemon's ownership of a session with no
        // worker, so the shell, the directory, the geometry and the creation time it holds are
        // still what a person is shown.
        self.archive().bring_forward(session_id);
        let path = self.paths.journal_database(session_id);
        let summary = kr_worker::journal::Journal::open_read_only(&path)
            .ok()
            .and_then(|journal| journal.read_session(session_id).ok().flatten());
        let gave_none = summary.is_none() && path.exists();
        (summary, gave_none)
    }

    /// Describes a closed session from what its worker recorded, or from what is left.
    pub(super) async fn closed_session(
        &self,
        closure: &ClosureRecord,
        display_number: kr_protocol::session::DisplayNumber,
    ) -> SessionSummary {
        self.described_closed_session(closure, display_number)
            .await
            .summary
    }

    /// Describes a closed session as [`Self::closed_session`] does, and says whether its journal is
    /// there and gave no summary, so that the summary is built from the closure alone and a later
    /// look may describe the session better: the journal may be brought forward, or found to hold
    /// the session.
    pub(super) async fn described_closed_session(
        &self,
        closure: &ClosureRecord,
        display_number: kr_protocol::session::DisplayNumber,
    ) -> DescribedSession {
        // The worker recorded what its session was. Using it keeps the shell, the directory, the
        // geometry and the creation time a person sees after the session has closed - but only
        // where this host established that the worker ended. A closure this host wrote over a
        // death it could not confirm says so in its own surviving list, and then the store stays
        // shut and the summary is built from the closure alone.
        if closure
            .surviving
            .iter()
            .any(|resource| resource.kind == UNACCOUNTED_WORKER)
        {
            return DescribedSession {
                summary: closed_summary(closure, self.paths.environment_id(), display_number),
                journal_gave_none: false,
            };
        }
        match self.recovered_summary(closure.session_id) {
            (Some(mut summary), _) => {
                summary.state = SessionState::Closed;
                summary.attachment_count = U64::ZERO;
                summary.application_state = Nullable::null();
                summary.application = None;
                summary.root_process = Nullable::null();
                summary.closure = Nullable::some(closure.clone());
                DescribedSession {
                    summary,
                    journal_gave_none: false,
                }
            }
            (None, journal_gave_none) => DescribedSession {
                summary: closed_summary(closure, self.paths.environment_id(), display_number),
                journal_gave_none,
            },
        }
    }
}

/// A closed session as it is described, with whether its journal is there and gave no summary.
pub(super) struct DescribedSession {
    pub(super) summary: SessionSummary,
    /// The session's journal file is there and gave no summary (it is of an earlier schema and
    /// could not be brought forward, it holds no record of the session, or it cannot be read), so
    /// `summary` is built from the closure alone.
    pub(super) journal_gave_none: bool,
}

/// The sessions a list describes, one for each session identifier.
///
/// A session is described by its worker, by its closure, or from the registry's rows when neither
/// does, and a list takes those one pass after another. Holding them by identifier makes a
/// session listed twice impossible however the passes interleave with a closure being recorded: a
/// closure replaces what a worker said of the session before it, and a description from the
/// registry's rows never replaces another.
#[derive(Default)]
struct Listed(std::collections::BTreeMap<SessionId, SessionSummary>);

impl Listed {
    /// Describes a session, replacing any earlier description of it.
    fn describe(&mut self, session: SessionSummary) {
        self.0.insert(session.session_id, session);
    }

    /// Describes a session unless it is already described.
    fn describe_unless_described(&mut self, session: SessionSummary) {
        self.0.entry(session.session_id).or_insert(session);
    }

    /// The descriptions, by display number.
    fn into_sorted(self) -> Vec<SessionSummary> {
        let mut sessions: Vec<SessionSummary> = self.0.into_values().collect();
        sessions.sort_by_key(|session| session.display_number.get());
        sessions
    }
}

impl Controller {
    /// Describes every session this daemon holds that no worker described and no closure covers.
    ///
    /// A list is every session the registry holds that has not closed, which is what `host.info`
    /// counts as live or creating: a worker that cannot be reached now is no less the session's, a
    /// create whose worker has not reported is a session being created, and a reservation
    /// recovery has not resolved still occupies a place. Each is described from the registry's own
    /// rows ([`unresolved_summary`]) and none is described as more than they say.
    async fn unresolved_sessions(
        &self,
        settled: &std::collections::BTreeSet<SessionId>,
    ) -> Result<Vec<SessionSummary>> {
        let registry = self.registry.lock().await;
        let workers = registry.workers()?;
        let mut described = Vec::new();
        for phase in [
            LaunchPhase::Reserved,
            LaunchPhase::Spawned,
            LaunchPhase::Claimed,
            LaunchPhase::Live,
            LaunchPhase::Fenced,
        ] {
            for reservation in registry.reservations_in(phase)? {
                let session_id = reservation.session_id;
                if settled.contains(&session_id) || registry.closure(session_id)?.is_some() {
                    continue;
                }
                let worker = workers.iter().find(|row| row.session_id == session_id);
                let desktop = registry.desktop_of(session_id)?;
                described.push(unresolved_summary(
                    self.paths.environment_id(),
                    &reservation,
                    worker,
                    desktop,
                ));
            }
        }
        Ok(described)
    }
}

/// Describes one session from the registry's rows alone, when nothing else describes it.
///
/// The state is the registry's: creating until a worker has reported, live after, as the worker's
/// row records it, and closing for a reservation this daemon fenced, whose worker it never reaches
/// again and whose end it is resolving. The shell, the directory, the geometry and the profile are
/// what the create asked for, where it named them: a choice it left to the host is not known here,
/// so the shell and the directory read empty and the geometry the invisible default, as for a
/// closed session whose worker did not describe it. Nothing else of a session is known without its
/// worker, so it has no attachments, no application and no root process.
fn unresolved_summary(
    environment_id: EnvironmentId,
    reservation: &crate::registry::Reservation,
    worker: Option<&crate::registry::WorkerRecord>,
    desktop: Option<kr_protocol::identity::DesktopBinding>,
) -> SessionSummary {
    let state = match reservation.phase {
        LaunchPhase::Reserved | LaunchPhase::Spawned | LaunchPhase::Claimed => {
            SessionState::Creating
        }
        LaunchPhase::Live => worker.map_or(SessionState::Live, |row| row.state),
        LaunchPhase::Fenced => SessionState::Closing,
        LaunchPhase::Failed | LaunchPhase::Closed => SessionState::Closed,
    };
    let intent = reservation
        .create_intent
        .as_deref()
        .and_then(|recorded| super::create::recorded_create(recorded).ok());
    SessionSummary {
        session_id: reservation.session_id,
        session_epoch: kr_protocol::ids::SessionEpoch::V1,
        environment_id,
        display_number: reservation.display_number,
        state,
        shell_mode: intent
            .as_ref()
            .map_or(kr_protocol::session::ShellMode::NativeCompat, |create| {
                create.shell_mode
            }),
        shell_path: intent
            .as_ref()
            .and_then(|create| create.shell.as_ref().cloned())
            .unwrap_or_default(),
        cwd: intent
            .as_ref()
            .and_then(|create| create.cwd.as_ref().cloned())
            .unwrap_or_default(),
        worker_profile: worker.map(|row| row.profile).unwrap_or_else(|| {
            intent
                .as_ref()
                .map_or(WorkerProfile::HeadlessUser, |create| create.worker_profile)
        }),
        desktop: desktop.unwrap_or_else(kr_protocol::identity::DesktopBinding::none),
        created_at_ms: reservation.created_at_ms,
        dimensions: intent
            .as_ref()
            .and_then(|create| create.dimensions.as_ref().copied())
            .unwrap_or(kr_protocol::session::INVISIBLE_DEFAULT_DIMENSIONS),
        attachment_count: U64::ZERO,
        application_state: Nullable::null(),
        root_process: Nullable::null(),
        closure: Nullable::null(),
        // The registry's rows do not hold where its environment came from.
        environment_sources: None,
        root: None,
        application: None,
    }
}

fn closed_summary(
    closure: &ClosureRecord,
    environment_id: EnvironmentId,
    display_number: kr_protocol::session::DisplayNumber,
) -> SessionSummary {
    SessionSummary {
        session_id: closure.session_id,
        session_epoch: closure.session_epoch,
        environment_id,
        display_number,
        state: SessionState::Closed,
        shell_mode: kr_protocol::session::ShellMode::NativeCompat,
        shell_path: String::new(),
        cwd: String::new(),
        worker_profile: WorkerProfile::HeadlessUser,
        desktop: kr_protocol::identity::DesktopBinding::none(),
        created_at_ms: closure.closed_at_ms,
        dimensions: kr_protocol::session::INVISIBLE_DEFAULT_DIMENSIONS,
        attachment_count: U64::ZERO,
        application_state: Nullable::null(),
        root_process: Nullable::null(),
        closure: Nullable::some(closure.clone()),
        environment_sources: None,
        root: None,
        application: None,
    }
}

/// A page of retained output with its bytes withheld, as the reader is told: the range the page
/// covered is gone.
pub(crate) fn withheld_page(
    page: &kr_protocol::recovery::HistoryPageResult,
) -> kr_protocol::recovery::HistoryPageResult {
    let gap = match page.gap.0 {
        Some(gap) => kr_protocol::recovery::HistoryGap {
            from_cursor: gap.from_cursor,
            to_cursor: page.next_cursor,
            cause: gap.cause,
        },
        None => kr_protocol::recovery::HistoryGap {
            from_cursor: page.from_cursor,
            to_cursor: page.next_cursor,
            cause: None,
        },
    };
    kr_protocol::recovery::HistoryPageResult {
        from_cursor: page.from_cursor,
        next_cursor: page.next_cursor,
        bytes: kr_protocol::scalars::Bytes::new(Vec::new()),
        oldest_retained_cursor: page.next_cursor,
        gap: Nullable::some(gap),
    }
}

/// The times of a closed session's output with the intervals withheld.
fn withheld_times(
    times: &kr_protocol::recovery::HistoryTimesResult,
) -> kr_protocol::recovery::HistoryTimesResult {
    kr_protocol::recovery::HistoryTimesResult {
        intervals: Vec::new(),
        next_cursor: times.next_cursor,
        complete: times.complete,
        unavailable: Nullable::some(
            "privacy mode was turned on while this was read, so the times are withheld".to_owned(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(session: u8, display: u64, state: SessionState) -> SessionSummary {
        let mut summary = closed_summary(
            &super::super::a_read_that_meets_a_worker_on_its_way_out::closure_of(SessionId::new(
                kr_protocol::scalars::Uuid::from_bytes([session; 16]),
            )),
            EnvironmentId::new(kr_protocol::scalars::Uuid::from_bytes([1; 16])),
            kr_protocol::session::DisplayNumber::new(display),
        );
        summary.state = state;
        summary
    }

    /// A session a worker described and whose closure was recorded after it is listed once, as the
    /// closure has it; a description from the registry's rows never replaces another; and the list
    /// is in display order, not in the order of the identifiers, which here run the other way.
    #[test]
    fn a_session_is_listed_once_however_the_passes_describe_it() {
        let mut listed = Listed::default();
        listed.describe(summary(3, 2, SessionState::Live));
        listed.describe(summary(2, 1, SessionState::Live));
        // The closure of the session numbered 2 is recorded after its worker described it.
        listed.describe(summary(3, 2, SessionState::Closed));
        // The registry's rows describe the session numbered 1 as creating, and a session no worker
        // described.
        listed.describe_unless_described(summary(2, 1, SessionState::Creating));
        listed.describe_unless_described(summary(1, 3, SessionState::Creating));

        let sessions = listed.into_sorted();
        assert_eq!(
            sessions
                .iter()
                .map(|session| (session.display_number.get(), session.state))
                .collect::<Vec<_>>(),
            vec![
                (1, SessionState::Live),
                (2, SessionState::Closed),
                (3, SessionState::Creating)
            ]
        );
    }
}
