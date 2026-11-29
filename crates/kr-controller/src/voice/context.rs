//! The reading seam: session facts, filtered once by the shared host-side filter.
//!
//! Section 10 enforces the grant's history lower bound **once**, in `kr_worker::history_filter`,
//! with voice context one of its eight named callers. That is what happens here, on this side of
//! the crate boundary, because only this side may reach the filter. The viewer scope is built from
//! the requesting device's grant and from nothing else, so a selection can never use the host
//! owner's broader history: `ViewerScope::owner()` is not called in this module and the seam has
//! no shape that could ask for it.

use std::sync::Arc;

use kr_protocol::grant::Grant;
use kr_protocol::ids::{ApprovalRequestId, SessionId};
use kr_protocol::scalars::Digest256;
use kr_protocol::session::{SessionState, SessionSummary};
use kr_voice::seams::{
    ContextItem, ContextRequest, ContextSource, GatheredContext, SelectedItem, VoiceFuture,
    WithheldRun,
};
use kr_worker::history_filter::{HistoryFilter, Surface, Timed, ViewerScope};

use crate::privacy::Published;
use crate::voice::KeptOut;

/// What this host can say about one session, before any filtering.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionSnapshot {
    /// The session's description, with the moment it describes.
    pub description: Option<ContextItem>,
    /// What a model on this host wrote of the session, labelled as that, placed at the session's
    /// start because it summarises the session from its start. Apart from the description, so that
    /// a bound that withholds one does not decide the other.
    pub generated: Option<ContextItem>,
    /// The current working directory.
    pub working_directory: Option<ContextItem>,
    /// The active application.
    pub active_application: Option<ContextItem>,
    /// Summaries of the decisions waiting on a person.
    pub pending_decisions: Vec<ContextItem>,
    /// Semantic messages, oldest first.
    pub recent_messages: Vec<ContextItem>,
    /// Content from classes the person selected.
    pub selected: Vec<SelectedItem>,
    /// The resources it was read from, as this host names them.
    pub resources: Vec<String>,
    /// What this host could not read at all, so a gap is visible rather than silent.
    pub unavailable: Vec<WithheldRun>,
    /// What this host kept out for a reason of its own, with the moment each item was produced:
    /// a caller is told of it only as far as its history reaches.
    pub kept_out: Vec<KeptOut>,
}

impl SessionSnapshot {
    /// Adds what the session's worker holds: its decisions and its semantic messages, and what of
    /// them could not be read. They are placed in the snapshot beside the daemon's own half, so
    /// that one filter and one selection act on both.
    #[must_use]
    pub fn with_worker_half(mut self, half: super::WorkerHalf) -> Self {
        self.pending_decisions = half.decisions;
        self.recent_messages = half.messages;
        self.unavailable.extend(half.unavailable);
        self.kept_out.extend(half.kept_out);
        self
    }
}

/// What this host can say about one session, with the moment each fact was produced.
///
/// The moment is the whole point. A grant's history lower bound is checked against the time
/// content was *produced*, so a fact carried under the time it was *read* would let a retained
/// summary of a session that closed long ago pass a bound written afterwards. The shell a session
/// runs, its display number and the directory it started in are all fixed when the session is
/// created, so the creation time is theirs, and a session's retained summary keeps it after the
/// session closes. What the summary cannot place in time — the foreground, which changes while the
/// session runs and carries no moment of its own — is named as missing rather than carried.
#[must_use]
pub fn snapshot_of(summary: &SessionSummary, session_id: SessionId) -> SessionSnapshot {
    let created_at_ms = summary.created_at_ms.get();
    let at_creation = |text: String| ContextItem::new(text, created_at_ms);
    SessionSnapshot {
        generated: None,
        // The session's own description is the shell it runs and where it runs it. Both are facts
        // this daemon holds itself, so the description never rests on something it would have to
        // ask a worker for.
        description: description_text(summary, None, false).map(at_creation),
        working_directory: (!summary.cwd.is_empty()).then(|| at_creation(summary.cwd.clone())),
        active_application: None,
        // The worker's half is the worker's to give: a caller that has read it adds it with
        // [`SessionSnapshot::with_worker_half`].
        pending_decisions: Vec::new(),
        recent_messages: Vec::new(),
        selected: Vec::new(),
        resources: vec![format!("session:{session_id}")],
        unavailable: vec![WithheldRun {
            reason: "this host cannot say when the foreground last changed".to_owned(),
            count: 1,
        }],
        kept_out: Vec::new(),
    }
}

/// What this host can say about one session, with what the description host says of it.
///
/// Each part keeps its own moment, because that is what a grant's history bound is checked
/// against:
///
/// - What a model wrote is placed at the session's start. It summarises the session from its
///   start, so a grant whose history begins after the start is not shown it, and it is carried
///   apart from the description, labelled as written by a model that may be wrong.
/// - A name a person pinned is part of the description, from the moment the session started.
/// - The directory and the program the description host observed carry the moment it observed
///   them. Where the session started stays with the description, and is read as the working
///   directory only while nothing has been observed. The foreground is reported unavailable
///   until a program is observed, and again once its command has ended, because the host keeps a
///   program only while its command runs.
#[must_use]
pub fn snapshot_with(
    summary: &SessionSummary,
    session_id: SessionId,
    described: &crate::describe::VoiceDescription,
) -> SessionSnapshot {
    let created_at_ms = summary.created_at_ms.get();
    let mut snapshot = snapshot_of(summary, session_id);
    snapshot.description = description_text(
        summary,
        described.pinned.as_deref(),
        described.directory.is_some(),
    )
    .map(|text| ContextItem::new(text, created_at_ms));
    snapshot.generated = described.generated.as_ref().map(|written| {
        ContextItem::new(
            format!(
                "described by a local model, which may be wrong: \"{}\": {}",
                written.title, written.activity
            ),
            created_at_ms,
        )
    });
    if let Some(directory) = &described.directory {
        snapshot.working_directory = Some(ContextItem::new(&directory.text, directory.at_ms));
    }
    if let Some(application) = &described.application {
        snapshot.active_application = Some(ContextItem::new(&application.text, application.at_ms));
        snapshot
            .unavailable
            .retain(|run| !run.reason.contains("foreground"));
    }
    snapshot
}

/// What a session is, from what this daemon holds of it: its number, a name a person pinned, the
/// shell it runs, and where it started when `started_in` asks for that.
fn description_text(
    summary: &SessionSummary,
    pinned: Option<&str>,
    started_in: bool,
) -> Option<String> {
    if summary.shell_path.is_empty() {
        return None;
    }
    // A closed session ran its shell; it does not run it. The tense is part of the fact, and a
    // summary built from this must not say a session that ended is still going.
    let tense = if summary.state == SessionState::Closed {
        "ran"
    } else {
        "running"
    };
    let mut text = format!("session {}", summary.display_number);
    if let Some(name) = pinned {
        text.push_str(&format!(", named \"{name}\","));
    }
    text.push_str(&format!(" {tense} {}", summary.shell_path));
    if started_in && !summary.cwd.is_empty() {
        text.push_str(&format!(", started in {}", summary.cwd));
    }
    Some(text)
}

/// Where the session facts come from.
///
/// Declared here rather than taken as a closure so the one implementation that reaches the
/// registry and the worker is a named type a reader can find.
pub trait SessionFacts: Send + Sync + std::fmt::Debug {
    /// Everything this host can say about one session.
    fn snapshot<'a>(&'a self, session_id: SessionId) -> VoiceFuture<'a, SessionSnapshot>;

    /// The digest of one approval request's details, as this host holds them.
    fn approval_digest<'a>(
        &'a self,
        session_id: SessionId,
        approval_request_id: &'a ApprovalRequestId,
    ) -> VoiceFuture<'a, Option<Digest256>>;

    /// The display number of one session, as a person says it, when this host holds one for it.
    ///
    /// # Errors
    ///
    /// Returns an error when the host's records cannot be read. A failed read is not a number, and
    /// it is not the answer for a session without one.
    fn display_number<'a>(&'a self, session_id: SessionId) -> VoiceFuture<'a, Option<u64>>;

    /// The state of privacy mode as it stands now, which a reading is noted under before it is
    /// made.
    ///
    /// A snapshot carries a model's text, what the description host observed and what the
    /// session's worker holds of its agents, and privacy mode removes all three when it is
    /// enabled. A source that cannot read the state without waiting, or at all, answers a state
    /// that no change of privacy mode publishes, so that [`Self::unmoved`] of it is false once the
    /// state can be read.
    fn privacy(&self) -> Published;

    /// Whether privacy mode is still in the state `decided` and no change of it is being made.
    ///
    /// A reading that may carry a model's text or what the description host observed is given
    /// only while this holds for the state it was noted under; otherwise it is made again. A
    /// source that cannot say answers no.
    fn unmoved(&self, decided: Published) -> bool;
}

/// The context source: session facts through the shared host-side filter.
#[derive(Debug)]
pub struct FilteredContext {
    facts: Arc<dyn SessionFacts>,
}

impl FilteredContext {
    /// Builds the seam over one source of session facts.
    #[must_use]
    pub const fn new(facts: Arc<dyn SessionFacts>) -> Self {
        Self { facts }
    }
}

/// One item, so the filter can place it in time.
struct Placed(ContextItem);

impl Timed for Placed {
    fn produced_at_ms(&self) -> u64 {
        self.0.produced_at_ms
    }
}

/// Runs the decisions waiting on a person through the filter's reach and not its age test.
///
/// A decision that is still pending is current state, so it is carried whatever its age, provided
/// the grant reaches the session's content at all. The filter says whether it does:
/// [`HistoryFilter::first_moment`] names a moment only for a viewer that may see the session and
/// reaches retained content. A grant that does not is given none of them: the filter drops each,
/// and tells a count of it only as it does for any other item.
fn admit_current(
    filter: &HistoryFilter,
    items: Vec<ContextItem>,
    withheld: &mut Vec<WithheldRun>,
) -> Vec<ContextItem> {
    if filter.first_moment(Surface::VoiceContext).is_some() {
        return items;
    }
    admit(filter, items, withheld)
}

/// Runs one run of items through the filter and records what it kept back.
fn admit(
    filter: &HistoryFilter,
    items: Vec<ContextItem>,
    withheld: &mut Vec<WithheldRun>,
) -> Vec<ContextItem> {
    let filtered = filter.filter(Surface::VoiceContext, items.into_iter().map(Placed));
    // What the history bound withheld, and what a grant with no retained history was kept from,
    // is not told: a number would say how much lies outside the history the grant reaches.
    for run in filtered
        .withheld
        .iter()
        .filter(|run| run.reason.is_counted())
    {
        withheld.push(WithheldRun {
            reason: run.reason.to_string(),
            count: run.count,
        });
    }
    filtered.kept.into_iter().map(|placed| placed.0).collect()
}

/// The same for one optional item.
fn admit_one(
    filter: &HistoryFilter,
    item: Option<ContextItem>,
    withheld: &mut Vec<WithheldRun>,
) -> Option<ContextItem> {
    admit(filter, item.into_iter().collect(), withheld)
        .into_iter()
        .next()
}

/// Runs one snapshot through the shared host-side filter under one grant's scope.
///
/// Every read of a session's content that voice serves goes through here, whether it was asked for
/// as context or produced as the result of an effect: a bound applied on one path and not the
/// other is a bound with a way round it.
#[must_use]
pub fn filtered(snapshot: SessionSnapshot, grant: &Grant) -> GatheredContext {
    // One scope, built from the grant the host already checked. Nothing here builds a scope from
    // a role, a label, a capability or the host owner's own authority.
    let filter = HistoryFilter::new(scope_of(grant));
    let mut withheld = snapshot.unavailable.clone();
    // What this host kept out for a reason of its own is told only as far as the caller's history
    // reaches: the owner and a grant that reaches every moment are told all of it.
    for run in &snapshot.kept_out {
        let reached = run
            .produced_at_ms
            .iter()
            .filter(|at| filter.reaches(Surface::VoiceContext, **at))
            .count() as u64;
        if reached > 0 {
            withheld.push(WithheldRun {
                reason: run.reason.to_owned(),
                count: reached,
            });
        }
    }

    // Selecting a class is a person saying they want it, not authority to read it: each selected
    // item is held to the history bound like any other.
    let mut selected: Vec<SelectedItem> = Vec::new();
    for entry in snapshot.selected {
        if let Some(item) = admit_one(&filter, Some(entry.item), &mut withheld) {
            selected.push(SelectedItem {
                class: entry.class,
                item,
            });
        }
    }

    // What a model wrote is admitted on its own moment and joined to the description only when it
    // is admitted: a bound that keeps one back says nothing of the other.
    let description = admit_one(&filter, snapshot.description, &mut withheld);
    let written = admit_one(&filter, snapshot.generated, &mut withheld);
    let session_description = match (description, written) {
        (Some(mut description), Some(written)) => {
            description.text.push_str("; ");
            description.text.push_str(&written.text);
            Some(description)
        }
        (None, Some(written)) => Some(written),
        (description, None) => description,
    };

    GatheredContext {
        session_description,
        working_directory: admit_one(&filter, snapshot.working_directory, &mut withheld),
        active_application: admit_one(&filter, snapshot.active_application, &mut withheld),
        pending_decisions: admit_current(&filter, snapshot.pending_decisions, &mut withheld),
        recent_messages: admit(&filter, snapshot.recent_messages, &mut withheld),
        selected,
        resources: snapshot.resources,
        withheld,
    }
}

impl ContextSource for FilteredContext {
    fn gather<'a>(&'a self, request: &'a ContextRequest) -> VoiceFuture<'a, GatheredContext> {
        Box::pin(async move {
            let snapshot = self.facts.snapshot(request.session_id).await?;
            Ok(filtered(snapshot, &request.grant))
        })
    }

    fn approval_details<'a>(
        &'a self,
        session_id: SessionId,
        approval_request_id: &'a ApprovalRequestId,
    ) -> VoiceFuture<'a, Option<Digest256>> {
        self.facts.approval_digest(session_id, approval_request_id)
    }

    fn display_numbers<'a>(
        &'a self,
        sessions: &'a [SessionId],
    ) -> VoiceFuture<'a, Vec<(SessionId, u64)>> {
        Box::pin(async move {
            let mut numbered = Vec::with_capacity(sessions.len());
            for session_id in sessions {
                if let Some(number) = self.facts.display_number(*session_id).await? {
                    numbered.push((*session_id, number));
                }
            }
            Ok(numbered)
        })
    }
}

/// The viewer scope for one grant.
///
/// A separate function so there is exactly one place this module builds a scope, and so a reader
/// can see that the only input is the grant.
fn scope_of(grant: &Grant) -> ViewerScope {
    ViewerScope::from_grant(grant)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kr_protocol::grant::{EnvironmentSelector, GrantExpiry, HistoryScope, SessionSelector};
    use kr_protocol::identity::{DesktopBinding, WorkerProfile};
    use kr_protocol::ids::{AuthorityRevision, DeviceId, EnvironmentId, GrantId, SessionEpoch};
    use kr_protocol::rights::ActionRight;
    use kr_protocol::scalars::{CanonicalSet, Nullable, TimestampMs, U64, Uuid};
    use kr_protocol::session::{
        ClosureReason, ClosureRecord, DisplayNumber, Durability, OwnershipCoverage, ShellMode,
    };

    fn session_id() -> SessionId {
        SessionId::new(Uuid::from_bytes([0xa1; 16]))
    }

    fn summary(created_at_ms: u64) -> SessionSummary {
        SessionSummary {
            session_id: session_id(),
            session_epoch: SessionEpoch::new(1),
            environment_id: EnvironmentId::new(Uuid::from_bytes([0xe0; 16])),
            display_number: DisplayNumber::new(3),
            state: SessionState::Live,
            shell_mode: ShellMode::Managed,
            shell_path: "/bin/zsh".to_owned(),
            cwd: "/work/kalareach".to_owned(),
            worker_profile: WorkerProfile::HeadlessUser,
            desktop: DesktopBinding::none(),
            created_at_ms: kr_protocol::scalars::TimestampMs::new(created_at_ms),
            dimensions: kr_protocol::session::INVISIBLE_DEFAULT_DIMENSIONS,
            attachment_count: U64::ZERO,
            application_state: Nullable::some(kr_protocol::session::ApplicationState::AgentBusy),
            root_process: Nullable::null(),
            closure: Nullable::null(),
            environment_sources: None,
            root: None,
            application: None,
        }
    }

    /// KR-REQ-15.20: a fact carries the moment it was produced, which for the shell and the
    /// directory is the moment the session was created.
    #[test]
    fn a_session_fact_carries_the_moment_the_session_was_created() {
        let snapshot = snapshot_of(&summary(1_000), session_id());
        let description = snapshot.description.expect("a description");
        assert_eq!(description.produced_at_ms, 1_000);
        assert!(description.text.contains("/bin/zsh"), "{description:?}");
        let directory = snapshot.working_directory.expect("a working directory");
        assert_eq!(directory.produced_at_ms, 1_000);
    }

    /// KR-REQ-15.20: the foreground has no moment this host can name, so it is reported as
    /// unavailable rather than carried under the moment it was read.
    #[test]
    fn the_foreground_is_reported_as_missing_rather_than_timed_by_the_read() {
        let snapshot = snapshot_of(&summary(1_000), session_id());
        assert!(snapshot.active_application.is_none());
        assert!(
            snapshot
                .unavailable
                .iter()
                .any(|run| run.reason.contains("foreground")),
            "{:?}",
            snapshot.unavailable
        );
    }

    /// A source of session facts a test hands to the filter.
    #[derive(Debug)]
    struct Facts(SessionSnapshot);

    impl SessionFacts for Facts {
        fn snapshot<'a>(&'a self, _session_id: SessionId) -> VoiceFuture<'a, SessionSnapshot> {
            let snapshot = self.0.clone();
            Box::pin(async move { Ok(snapshot) })
        }

        fn approval_digest<'a>(
            &'a self,
            _session_id: SessionId,
            _approval_request_id: &'a ApprovalRequestId,
        ) -> VoiceFuture<'a, Option<Digest256>> {
            Box::pin(async move { Ok(None) })
        }

        fn display_number<'a>(&'a self, _session_id: SessionId) -> VoiceFuture<'a, Option<u64>> {
            Box::pin(async move { Ok(None) })
        }

        fn privacy(&self) -> Published {
            Published::default()
        }

        fn unmoved(&self, decided: Published) -> bool {
            decided == Published::default()
        }
    }

    fn device_grant(lower_bound_ms: u64) -> Grant {
        Grant {
            grant_id: GrantId::new(Uuid::from_bytes([1; 16])),
            parent_grant_id: Nullable::null(),
            issuer_device_id: DeviceId::new(Uuid::from_bytes([0xf0; 16])),
            recipient_device_id: DeviceId::new(Uuid::from_bytes([0xf1; 16])),
            authority_revision: AuthorityRevision::new(1),
            environment_selector: EnvironmentSelector::Any,
            session_selector: SessionSelector::Any,
            actions: [ActionRight::SessionView].into_iter().collect(),
            history: HistoryScope {
                lower_bound_ms: Nullable::some(TimestampMs::new(lower_bound_ms)),
                include_live_screen: true,
                named_questions: CanonicalSet::from_iter([]),
                named_approvals: CanonicalSet::from_iter([]),
            },
            expiry: GrantExpiry::Never,
            organisation: Nullable::null(),
        }
    }

    /// KR-REQ-15.20 and KR-REQ-10.49: the gathering runs through the shared host-side filter under
    /// a scope built from the requesting device's own grant, so content produced before that
    /// grant's history begins is kept back rather than carried. What the bound withheld is not
    /// told as a count: `the_run_the_history_bound_withheld_is_absent_and_the_policy_runs_are_counted`
    /// holds that. For 10.49 this is the voice-context surface only: the other surfaces have
    /// their own cases.
    #[tokio::test]
    async fn content_older_than_the_requesting_devices_bound_is_kept_back() {
        let facts = Facts(SessionSnapshot {
            description: Some(ContextItem::new("session 3 running /bin/zsh", 500)),
            working_directory: Some(ContextItem::new("/work", 2_000)),
            recent_messages: vec![
                ContextItem::new("before the bound", 500),
                ContextItem::new("after the bound", 2_500),
            ],
            ..SessionSnapshot::default()
        });
        let source = FilteredContext::new(Arc::new(facts));
        let gathered = source
            .gather(&ContextRequest {
                session_id: session_id(),
                grant: device_grant(1_000),
                selected: CanonicalSet::from_iter([]),
            })
            .await
            .expect("the gathering runs");

        assert!(
            gathered.session_description.is_none(),
            "a description produced before this device's history begins is not carried"
        );
        assert_eq!(
            gathered.working_directory.expect("the directory").text,
            "/work"
        );
        assert_eq!(
            gathered
                .recent_messages
                .iter()
                .map(|item| item.text.as_str())
                .collect::<Vec<_>>(),
            vec!["after the bound"]
        );
    }

    /// KR-REQ-15.20: a decision waiting on a person is current state, so a grant that reaches the
    /// session's content at all is carried it whatever its age, while a message from before the
    /// bound is kept back and not counted.
    #[tokio::test]
    async fn a_pending_decision_is_carried_whatever_its_age() {
        let facts = Facts(SessionSnapshot {
            pending_decisions: vec![
                ContextItem::new("question: old", 100),
                ContextItem::new("question: recent", 2_500),
            ],
            recent_messages: vec![ContextItem::new("before the bound", 500)],
            ..SessionSnapshot::default()
        });
        let gathered = FilteredContext::new(Arc::new(facts))
            .gather(&ContextRequest {
                session_id: session_id(),
                grant: device_grant(1_000),
                selected: CanonicalSet::from_iter([]),
            })
            .await
            .expect("the gathering runs");

        assert_eq!(
            gathered
                .pending_decisions
                .iter()
                .map(|item| item.text.as_str())
                .collect::<Vec<_>>(),
            vec!["question: old", "question: recent"]
        );
        assert!(gathered.recent_messages.is_empty());
        assert!(
            gathered.withheld.is_empty(),
            "what the bound keeps back is not counted: {:?}",
            gathered.withheld
        );
    }

    /// KR-REQ-15.20: only the age of a decision is not asked about. A grant with no retained
    /// history, and a grant that cannot view the session, reach no decision: each is kept back, and
    /// neither is told a number, as for any other item. The grant here that has no retained history
    /// keeps the live screen, which this surface is not, so the filter's reason for it is the
    /// screen's; the other grant's decision lies before its bound, which the filter reads before
    /// the right the grant lacks. Neither reason is counted.
    #[tokio::test]
    async fn a_grant_that_reaches_no_content_is_carried_no_decision() {
        let no_history = {
            let mut grant = device_grant(1_000);
            grant.history.lower_bound_ms = Nullable::null();
            grant
        };
        let no_view = {
            let mut grant = device_grant(1_000);
            grant.actions = CanonicalSet::from_iter([]);
            grant
        };
        for grant in [no_history, no_view] {
            let facts = Facts(SessionSnapshot {
                pending_decisions: vec![ContextItem::new("question: old", 100)],
                ..SessionSnapshot::default()
            });
            let gathered = FilteredContext::new(Arc::new(facts))
                .gather(&ContextRequest {
                    session_id: session_id(),
                    grant,
                    selected: CanonicalSet::from_iter([]),
                })
                .await
                .expect("the gathering runs");
            assert!(gathered.pending_decisions.is_empty(), "{gathered:?}");
            assert!(
                gathered.withheld.is_empty(),
                "a grant that reaches no content is not told how much it is kept from: {:?}",
                gathered.withheld
            );
        }
    }

    /// KR-REQ-15.20: what a model wrote of a session is shown, labelled, only to a grant whose
    /// history reaches the session's start, and is gated apart from the description: a bound that
    /// keeps the description back does not decide it, and one that admits the description does not
    /// carry it. The control is the grant that reaches the start, which is shown both.
    #[tokio::test]
    async fn generated_text_is_shown_only_to_a_grant_that_reaches_the_sessions_start() {
        let facts = Facts(SessionSnapshot {
            // A description from a later moment than the session's start, so that a bound between
            // the two admits the one and not the other.
            description: Some(ContextItem::new("session 3 running /bin/zsh", 2_000)),
            generated: Some(ContextItem::new(
                "described by a local model, which may be wrong: \"Pairing\": checks the flow",
                1_000,
            )),
            ..SessionSnapshot::default()
        });
        let source = FilteredContext::new(Arc::new(facts));
        let gather = |lower_bound_ms: u64| {
            let request = ContextRequest {
                session_id: session_id(),
                grant: device_grant(lower_bound_ms),
                selected: CanonicalSet::from_iter([]),
            };
            let source = &source;
            async move { source.gather(&request).await.expect("the gathering runs") }
        };

        let whole = gather(1_000).await;
        let text = whole.session_description.expect("described").text;
        assert!(text.contains("session 3 running /bin/zsh"), "{text}");
        assert!(
            text.contains("local model") && text.contains("checks the flow"),
            "{text}"
        );

        let partial = gather(1_500).await;
        let text = partial.session_description.expect("the description").text;
        assert_eq!(
            text, "session 3 running /bin/zsh",
            "the description a bound admits carries nothing the model wrote"
        );
    }

    /// The grant of a device with no `session.view` whose history reaches back to `lower_bound_ms`,
    /// so that the policy withholds what the bound lets through.
    fn grant_without_session_view(lower_bound_ms: u64) -> Grant {
        Grant {
            actions: std::iter::empty().collect(),
            ..device_grant(lower_bound_ms)
        }
    }

    /// KR-REQ-15.20: the run of items the history bound withheld is not in
    /// `withheld[]`, not present with a count of nothing, and the runs the policy withheld inside
    /// the history are, with their counts. Of the three messages, two are from before the bound and
    /// one is inside it, where the grant's missing `session.view` withholds it.
    #[test]
    fn the_run_the_history_bound_withheld_is_absent_and_the_policy_runs_are_counted() {
        let snapshot = SessionSnapshot {
            recent_messages: vec![
                ContextItem::new("first, before the bound", 500),
                ContextItem::new("second, before the bound", 600),
                ContextItem::new("inside the bound", 2_500),
            ],
            ..SessionSnapshot::default()
        };
        let gathered = filtered(snapshot, &grant_without_session_view(1_000));
        assert_eq!(
            gathered.withheld,
            vec![WithheldRun {
                reason: "no_session_view".to_owned(),
                count: 1
            }],
            "the bound's run is not told, and the policy's is"
        );
    }

    /// A grant that reaches no retained history is told
    /// no count of the items that were kept from it, whether or not it includes the live screen.
    #[test]
    fn a_grant_with_no_retained_history_is_told_no_count_of_what_was_kept_from_it() {
        for live_screen in [false, true] {
            let mut grant = device_grant(0);
            grant.history.lower_bound_ms = Nullable::null();
            grant.history.include_live_screen = live_screen;
            let snapshot = SessionSnapshot {
                recent_messages: vec![
                    ContextItem::new("early", 500),
                    ContextItem::new("late", 2_500),
                ],
                ..SessionSnapshot::default()
            };
            let gathered = filtered(snapshot, &grant);
            assert!(gathered.recent_messages.is_empty());
            assert!(
                gathered.withheld.is_empty(),
                "live screen {live_screen}: {:?}",
                gathered.withheld
            );
        }
    }

    /// Privacy mode last changed at 500, and the worker half holds items
    /// produced at 100, 200, 400 and 550. The daemon keeps out the first three, and tells each
    /// caller how many of them its history reaches: a history from 300 reaches the one at 400 and is
    /// told 1, a history from 450 reaches none and is shown no such run, a history that reaches
    /// every moment is told all 3, and a grant with no retained history is told no count.
    #[test]
    fn the_run_kept_out_for_privacy_counts_only_what_the_callers_history_reaches() {
        use crate::privacy::{CutoffSource, Published};
        use kr_worker::privacy::PrivacyGeneration;
        for (source, reason) in [
            (
                CutoffSource::PrivacyChange,
                crate::voice::AT_OR_BEFORE_PRIVACY_CHANGE,
            ),
            (
                CutoffSource::Restart,
                crate::voice::BEFORE_PRIVACY_CHANGE_OR_START,
            ),
        ] {
            let told = |grant: &Grant| -> Option<u64> {
                let half = crate::voice::WorkerHalf {
                    messages: [100, 200, 400, 550]
                        .map(|at| ContextItem::new(format!("at {at}"), at))
                        .to_vec(),
                    ..crate::voice::WorkerHalf::default()
                }
                .after(Published {
                    generation: PrivacyGeneration::new(1),
                    private: false,
                    since_ms: 500,
                    since_source: source,
                });
                let snapshot = SessionSnapshot::default().with_worker_half(half);
                filtered(snapshot, grant)
                    .withheld
                    .iter()
                    .find(|run| run.reason == reason)
                    .map(|run| run.count)
            };
            assert_eq!(told(&device_grant(300)), Some(1), "{reason}: from 300");
            assert_eq!(told(&device_grant(450)), None, "{reason}: from 450");
            assert_eq!(told(&device_grant(0)), Some(3), "{reason}: every moment");
            let mut none = device_grant(0);
            none.history.lower_bound_ms = Nullable::null();
            assert_eq!(told(&none), None, "{reason}: no retained history");
        }
    }

    /// KR-REQ-15.20: what a model wrote of a session is placed at the session's start, because it
    /// summarises the session from its start, and is carried apart from the description. A pinned
    /// name is in the description, and the model's text is not carried beside it. The control is
    /// the session with no description from the host, which keeps what this daemon holds.
    #[test]
    fn what_a_model_wrote_is_placed_at_the_sessions_start_and_apart_from_the_description() {
        use crate::describe::{GeneratedText, VoiceDescription};
        let generated = VoiceDescription {
            generated: Some(GeneratedText {
                title: "KalaReach pairing".to_owned(),
                activity: "Checks the code-entry flow".to_owned(),
            }),
            ..VoiceDescription::default()
        };
        let snapshot = snapshot_with(&summary(1_000), session_id(), &generated);
        let model = snapshot.generated.expect("what the model wrote");
        assert_eq!(model.produced_at_ms, 1_000, "the session's start");
        assert!(
            model.text.contains("local model")
                && model.text.contains("KalaReach pairing")
                && model.text.contains("Checks the code-entry flow"),
            "{model:?}"
        );
        let description = snapshot.description.expect("a description");
        assert!(
            !description.text.contains("KalaReach pairing"),
            "the description is not the model's: {description:?}"
        );

        let pinned = VoiceDescription {
            pinned: Some("Release 1.0".to_owned()),
            ..VoiceDescription::default()
        };
        let snapshot = snapshot_with(&summary(1_000), session_id(), &pinned);
        assert!(snapshot.generated.is_none());
        assert!(
            snapshot
                .description
                .expect("a description")
                .text
                .contains("Release 1.0")
        );

        let held = snapshot_with(&summary(1_000), session_id(), &VoiceDescription::default());
        assert_eq!(held, snapshot_of(&summary(1_000), session_id()));
    }

    /// KR-REQ-15.20: the directory and the application the description host observed carry the
    /// moments it observed them, which is what a grant's history bound is checked against, and
    /// the foreground is no longer reported as unavailable when it was observed. The control is the
    /// session the host has observed nothing of, which keeps the directory it started in at its
    /// creation and reports the foreground unavailable.
    #[test]
    fn the_observed_directory_and_application_carry_the_moments_they_were_observed() {
        use crate::describe::{Observed, VoiceDescription};
        let observed = VoiceDescription {
            directory: Some(Observed {
                text: "kalareach (main)".to_owned(),
                at_ms: 3_000,
            }),
            application: Some(Observed {
                text: "cargo".to_owned(),
                at_ms: 3_500,
            }),
            ..VoiceDescription::default()
        };
        let snapshot = snapshot_with(&summary(1_000), session_id(), &observed);
        let directory = snapshot.working_directory.expect("a directory");
        assert_eq!(directory.produced_at_ms, 3_000);
        assert!(directory.text.contains("kalareach"), "{directory:?}");
        let application = snapshot.active_application.expect("an application");
        assert_eq!(application.produced_at_ms, 3_500);
        assert_eq!(application.text, "cargo");
        assert!(
            !snapshot
                .unavailable
                .iter()
                .any(|run| run.reason.contains("foreground")),
            "{:?}",
            snapshot.unavailable
        );
        // Where the session started stays with the description, from the moment it started.
        let description = snapshot.description.expect("a description");
        assert!(
            description.text.contains("/work/kalareach") && description.produced_at_ms == 1_000,
            "{description:?}"
        );

        let nothing = snapshot_with(&summary(1_000), session_id(), &VoiceDescription::default());
        assert_eq!(
            nothing
                .working_directory
                .expect("a directory")
                .produced_at_ms,
            1_000
        );
        assert!(nothing.active_application.is_none());
        assert!(
            nothing
                .unavailable
                .iter()
                .any(|run| run.reason.contains("foreground"))
        );
    }

    /// KR-REQ-15.20 and KR-REQ-10.49: a closed session's retained summary keeps its own creation
    /// time, so a grant whose history begins after that session ended sees none of it. For 10.49
    /// this is the later-snapshot half of the history clause: a snapshot made now from a closed
    /// session's record is dated by its source and not by the moment it is read. It says nothing of
    /// generated text. That the filter keeps back what is dated before a bound is
    /// `content_older_than_the_requesting_devices_bound_is_kept_back`'s.
    #[test]
    fn a_retained_summary_of_a_closed_session_stays_behind_a_later_history_bound() {
        let closed = SessionSummary {
            state: SessionState::Closed,
            application_state: Nullable::null(),
            closure: Nullable::some(ClosureRecord {
                session_id: session_id(),
                session_epoch: SessionEpoch::new(1),
                reason: ClosureReason::RootExit,
                root_exit_code: Nullable::some(U64::ZERO),
                root_signal: Nullable::null(),
                terminated: Vec::new(),
                surviving: Vec::new(),
                ownership_coverage: OwnershipCoverage::Complete,
                durability: Durability::Durable,
                closed_at_ms: kr_protocol::scalars::TimestampMs::new(2_000),
            }),
            ..summary(1_000)
        };
        let snapshot = snapshot_of(&closed, session_id());
        let bound = 1_500;
        assert!(
            snapshot.description.expect("a description").produced_at_ms < bound,
            "the summary is the one the session had, not one produced by reading it now"
        );
        assert!(
            snapshot
                .working_directory
                .expect("a directory")
                .produced_at_ms
                < bound
        );
    }
}
