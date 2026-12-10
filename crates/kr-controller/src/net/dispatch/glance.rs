//! A glance: what a paired device is told of what each of up to sixty-four sessions is doing.
//!
//! The device names the sessions. The host decides the call once, tests each session against the
//! grant's selectors, asks the worker of each session that passes, all together under one bound,
//! and decides the call again before it answers. A session that the selectors do not admit has no
//! entry, and its worker is never asked; a worker that does not answer in time, or answers in a
//! way that cannot be shown, gives a session whose state is not available.

use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;
use std::task::Poll;
use std::time::Duration;

use kr_protocol::authority::MethodEntry;
use kr_protocol::envelope::{ControlFrame, Outcome, ParamsValue, Request, Response};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::glance::{
    GlanceState, MAX_GLANCE_SESSIONS, SessionGlanceEntry, SessionGlanceParams, SessionGlanceResult,
};
use kr_protocol::ids::{AuthorityRevision, SessionId};
use kr_protocol::method::Method;
use kr_protocol::scalars::Nullable;

use super::decision::Asked;
use super::opening::Scope;
use super::{RemoteConnection, failure};
use crate::service::ForwardedCall;

/// How long a glance waits, in all and for each worker.
///
/// The bounds cover the batch alone: the directory's lookup, the check that the worker's level
/// carries the read, the wait for the worker's link, its opening and the exchange. Outside both
/// stand the shape of the request, the decision of the call, the test of each session against the
/// grant's selectors, the decision after the batch, the check made when the answer is made, and
/// the write of the answer to the device.
#[derive(Clone, Copy, Debug)]
pub(super) struct GlanceBounds {
    /// How long one worker is given, from the wait for its link's slot to the end of its answer.
    pub(super) worker: Duration,
    /// How long the batch is given, from the first lookup of a session's worker to the last
    /// answer: the lookup and the check that the worker's level carries the read stand inside it.
    pub(super) batch: Duration,
}

impl GlanceBounds {
    /// What a glance is held to: two seconds for each worker, and half a second more for the
    /// batch, so that a worker that takes all of its time is still heard.
    pub(super) const STANDING: Self = Self {
        worker: Duration::from_secs(2),
        batch: Duration::from_millis(2_500),
    };
}

/// What the host found of one session that the grant's selectors admit.
enum Reached {
    /// The daemon holds no worker for the session: the session has no entry.
    NoWorker,
    /// The worker answered, and what it said can be shown.
    Answered(SessionGlanceEntry),
    /// The worker could not be read in time, or said what cannot be shown.
    NotAvailable,
}

/// The entry of a session whose state the host could not read now.
fn not_available(session_id: SessionId) -> SessionGlanceEntry {
    SessionGlanceEntry {
        session_id,
        state: GlanceState::NotAvailable,
        age_ms: Nullable::null(),
        stands_for_ms: Nullable::null(),
    }
}

/// What a worker's answer to the read of `session_id` shows: its one entry, under the identifier
/// of the request and not the one the worker wrote. An answer that does not hold exactly one entry,
/// or that names another session, shows nothing.
fn shown(session_id: SessionId, answer: SessionGlanceResult) -> Reached {
    match <[SessionGlanceEntry; 1]>::try_from(answer.sessions) {
        Ok([entry]) if entry.session_id == session_id => Reached::Answered(SessionGlanceEntry {
            session_id,
            ..entry
        }),
        _ => Reached::NotAvailable,
    }
}

impl RemoteConnection {
    /// Serves `session.glance` under the standing bounds.
    pub(super) async fn session_glance(
        &self,
        request: &Request,
        entry: &'static MethodEntry,
        validated: AuthorityRevision,
        asked: &mut Option<Asked>,
    ) -> ControlFrame {
        self.session_glance_within(request, entry, validated, asked, GlanceBounds::STANDING)
            .await
    }

    /// Serves `session.glance` within `bounds`, and keeps the decision of the call in `asked`, so
    /// that the answer is written under it.
    pub(super) async fn session_glance_within(
        &self,
        request: &Request,
        entry: &'static MethodEntry,
        validated: AuthorityRevision,
        asked: &mut Option<Asked>,
        bounds: GlanceBounds,
    ) -> ControlFrame {
        let answered = self
            .glance(request, entry, validated, asked, bounds)
            .await
            .and_then(|result| {
                ParamsValue::from_typed(&result).map_err(|error| {
                    ProtocolError::new(ErrorCode::StorageUnavailable, error.to_string())
                })
            });
        match answered {
            Ok(value) => {
                // Checked again now the answer is made, as every read is.
                if let Err(error) = self.authorised().await {
                    return failure(request.request_id, error);
                }
                ControlFrame::Response(Response {
                    request_id: request.request_id,
                    outcome: Outcome::Ok(value),
                })
            }
            Err(error) => failure(request.request_id, error),
        }
    }

    /// The glance of the sessions a request names.
    ///
    /// The order is: the shape of the request; the decision of the call; the test of each session
    /// against the grant's selectors, which is all that decides a session; then, only for a session
    /// that passed, the directory's lookup, the check of the worker's level and the read, all
    /// together under the batch's bound; then the decision of the call again, which is a decision
    /// at the grant's level whether or not any entry remains. A refusal of either decision refuses
    /// the whole call. A session the selectors do not admit has no entry and is asked of no one; a
    /// session whose worker fails is told as not available.
    async fn glance(
        &self,
        request: &Request,
        entry: &'static MethodEntry,
        validated: AuthorityRevision,
        asked: &mut Option<Asked>,
        bounds: GlanceBounds,
    ) -> std::result::Result<SessionGlanceResult, ProtocolError> {
        let params: SessionGlanceParams = request
            .params
            .to_typed()
            .map_err(|error| ProtocolError::new(ErrorCode::InvalidArgument, error.to_string()))?;
        let named = &params.session_ids;
        if named.is_empty()
            || named.len() > MAX_GLANCE_SESSIONS
            || named.iter().collect::<BTreeSet<_>>().len() != named.len()
        {
            return Err(ProtocolError::new(
                ErrorCode::InvalidArgument,
                format!("a glance names one to {MAX_GLANCE_SESSIONS} sessions, and none twice"),
            ));
        }
        let (decided, reachable) = self.decide_glance(entry, named)?;
        *asked = Some(decided.clone());

        let envelope = self.envelope(decided.acting.grant.grant_id, validated);
        let authority = self.authority_deadline(&decided)?;
        let standing = self.feed_standing(&decided.acting.grant);
        let still_admitted = || self.controller.refuse_while_the_feed_refuses(&standing);
        let history = &decided.acting.grant.history;
        let controller = &self.controller;
        let reads: Vec<_> = reachable
            .iter()
            .map(|&session_id| {
                let (envelope, still_admitted) = (&envelope, &still_admitted);
                async move {
                    let Some(worker) = controller.known_worker(session_id).await else {
                        return Reached::NoWorker;
                    };
                    let params = SessionGlanceParams {
                        session_ids: vec![session_id],
                    };
                    let call = ForwardedCall {
                        method: Method::SessionGlance,
                        params: &params,
                        actor: envelope,
                        authority_deadline_boot_ms: authority,
                        history: Some(history),
                    };
                    match controller
                        .forwarded_over_the_read_link::<SessionGlanceParams, SessionGlanceResult>(
                            &worker,
                            &call,
                            still_admitted,
                            bounds.worker,
                        )
                        .await
                    {
                        Ok(answer) => shown(session_id, answer),
                        Err(_) => Reached::NotAvailable,
                    }
                }
            })
            .collect();
        let reached = together_within(bounds.batch, reads).await;

        // Decided again now the batch has ended, whatever the workers said. A pairing grant is read
        // from the device's record as this connection holds it, and is held to the clocks, the
        // policy's leases and the rights ceiling as they stand now; a share is read again from the
        // grant store, so a share that was revoked or has run out refuses the call. A withdrawn
        // registration is found here for a share, because the decision notes the share against the
        // registration and refuses a connection that has none; for a pairing grant it is found when
        // the answer is made. The authority feed's refusal is found at the write of the answer, not
        // here.
        let over = match self.scope() {
            Scope::Session { session_id, .. } => Some(session_id),
            Scope::Open | Scope::Host => None,
        };
        self.ask_under(decided.acting.clone(), over, entry, false)?;

        let mut sessions = Vec::with_capacity(reachable.len());
        for (session_id, reached) in reachable.into_iter().zip(reached) {
            match reached {
                Some(Reached::Answered(entry)) => sessions.push(entry),
                Some(Reached::NoWorker) => {}
                Some(Reached::NotAvailable) | None => sessions.push(not_available(session_id)),
            }
        }
        Ok(SessionGlanceResult { sessions })
    }

    /// Decides the call of a glance, and says which of the sessions it names the decision admits.
    ///
    /// On a connection that is not scoped to a session, or is scoped to the host, the call is
    /// decided once, under the pairing grant and over no session, and each session is tested
    /// against that grant's selectors: the policy reads no session and the ceiling is one set for
    /// the host, so the decision for a session is the decision of the call and that test. No
    /// session is named to `acting_for`: with none named it could choose a share. On a connection
    /// scoped to a session, the grant the connection was opened under decides that session, and
    /// every other session named is left out, undecided.
    fn decide_glance(
        &self,
        entry: &'static MethodEntry,
        named: &[SessionId],
    ) -> std::result::Result<(Asked, Vec<SessionId>), ProtocolError> {
        match self.scope() {
            Scope::Open | Scope::Host => {
                let acting = self.acting_for(None, None)?;
                let decided = self.ask_under(acting, None, entry, false)?;
                let reachable = named
                    .iter()
                    .copied()
                    .filter(|session_id| self.admits(&decided.acting.grant, *session_id))
                    .collect();
                Ok((decided, reachable))
            }
            Scope::Session {
                session_id,
                grant_id,
            } => {
                let acting = self.acting_for(Some(session_id), Some(grant_id))?;
                let decided = self.ask_under(acting, Some(session_id), entry, false)?;
                let reachable = named
                    .iter()
                    .copied()
                    .filter(|named| *named == session_id)
                    .collect();
                Ok((decided, reachable))
            }
        }
    }
}

/// Runs `reads` together and returns what each answered, in their order. A read that has not
/// answered when `bound` ends is dropped, so that nothing it was waiting on goes on, and its place
/// holds nothing.
pub(super) async fn together_within<T, F>(bound: Duration, reads: Vec<F>) -> Vec<Option<T>>
where
    F: Future<Output = T>,
{
    let mut waiting: Vec<Option<Pin<Box<F>>>> =
        reads.into_iter().map(|r| Some(Box::pin(r))).collect();
    let mut answers: Vec<Option<T>> = waiting.iter().map(|_| None).collect();
    let all = std::future::poll_fn(|cx| {
        let mut unfinished = false;
        for (read, answer) in waiting.iter_mut().zip(answers.iter_mut()) {
            let Some(pending) = read else { continue };
            match pending.as_mut().poll(cx) {
                Poll::Ready(value) => {
                    *answer = Some(value);
                    // What a finished read held is let go now, not when the batch ends.
                    *read = None;
                }
                Poll::Pending => unfinished = true,
            }
        }
        if unfinished {
            Poll::Pending
        } else {
            Poll::Ready(())
        }
    });
    let _ = tokio::time::timeout(bound, all).await;
    drop(waiting);
    answers
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use tokio::sync::oneshot;

    use super::together_within;

    /// How long a case may run in all, on the real clock. Nothing is decided by it: a case that
    /// does not end by itself is the one thing that runs it out.
    const CASE_DEADLINE: Duration = Duration::from_secs(60);

    /// The bound a case injects where it waits for the bound to end the batch.
    const SHORT_BOUND: Duration = Duration::from_millis(100);

    /// How long a batch may take in a case that holds it to its bound: a batch that takes longer
    /// has no bound that works, and the case says so by an assertion of its own.
    const TEN_SECONDS: Duration = Duration::from_secs(10);

    /// Counts how many of its kind were dropped.
    struct Dropped(Arc<AtomicUsize>);

    impl Drop for Dropped {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// The answers of reads that finish in the reverse of the order they were given in are kept in
    /// the order they were given in.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn answers_keep_the_order_of_the_reads_that_made_them() {
        tokio::time::timeout(CASE_DEADLINE, async {
            let (first_tx, first_rx) = oneshot::channel::<u8>();
            let (second_tx, second_rx) = oneshot::channel::<u8>();
            let (third_tx, third_rx) = oneshot::channel::<u8>();
            let reads = vec![first_rx, second_rx, third_rx];
            let reads = reads
                .into_iter()
                .map(|rx| async move { rx.await.expect("the read is sent its answer") });
            let (answers, ()) =
                tokio::join!(together_within(CASE_DEADLINE, reads.collect()), async {
                    third_tx.send(3).expect("the third read waits");
                    second_tx.send(2).expect("the second read waits");
                    first_tx.send(1).expect("the first read waits");
                });
            assert_eq!(answers, vec![Some(1), Some(2), Some(3)]);
        })
        .await
        .expect("the case ends in time");
    }

    /// A read that has not answered when the bound ends has no answer, and is dropped before the
    /// batch returns: what it held is let go, and it cannot go on to answer later. The reads that
    /// did answer keep their answers.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_read_that_has_not_answered_at_the_bound_is_dropped() {
        tokio::time::timeout(CASE_DEADLINE, async {
            let dropped = Arc::new(AtomicUsize::new(0));
            let held = Dropped(Arc::clone(&dropped));
            let reads: Vec<std::pin::Pin<Box<dyn std::future::Future<Output = u8>>>> = vec![
                Box::pin(async { 7 }),
                Box::pin(async move {
                    let _held = held;
                    std::future::pending::<u8>().await
                }),
            ];
            let ended =
                tokio::time::timeout(TEN_SECONDS, together_within(SHORT_BOUND, reads)).await;
            assert!(ended.is_ok(), "the batch ended at its bound");
            let answers = ended.unwrap_or_default();
            assert_eq!(answers, vec![Some(7), None]);
            assert_eq!(dropped.load(Ordering::SeqCst), 1, "the read was dropped");
        })
        .await
        .expect("the case ends in time");
    }

    /// A batch with nothing in it ends at once, whatever its bound.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_batch_with_no_reads_ends_at_once() {
        tokio::time::timeout(CASE_DEADLINE, async {
            let none: Vec<std::future::Ready<u8>> = Vec::new();
            let ended =
                tokio::time::timeout(TEN_SECONDS, together_within(Duration::from_secs(600), none))
                    .await;
            assert!(ended.is_ok(), "an empty batch ended at once");
            assert!(ended.unwrap_or_default().is_empty());
        })
        .await
        .expect("the case ends in time");
    }
}
