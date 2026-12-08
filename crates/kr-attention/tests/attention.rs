//! The attention engine against section 25's rule set, section 24's reconstruction rule and
//! section 14's binding of a review acknowledgement to a version.

use std::collections::BTreeSet;

use kr_attention::engine::Outcome;
use kr_attention::event::{ApplicationNotice, EventCursor, EventKind, Fingerprint, SourceEvent};
use kr_attention::key::DERIVED_MARKER;
use kr_attention::{
    Attention, Claimant, Content, DeviceScope, HostReading, Liveness, Origin, Subject, Viewer,
};
use kr_protocol::attention::{
    AttentionAcknowledgeResult, AttentionAutomationSubject, AttentionGap, AttentionItem,
    AttentionItemRevision, AttentionKey, AttentionLevel, AttentionReadParams, AttentionReadResult,
    AttentionRouting, AttentionRule, AttentionSource, DEDUPLICATION_WINDOW_MS, IDLE_REMINDER_MS,
    LogViewState, MAX_RETAINED_ACTORS, MAX_RETAINED_ATTENTION_ITEMS, MAX_RETAINED_LOG_VIEWS,
    MAX_RETAINED_PENDING_INPUTS, MAX_REVIEW_SUBJECTS, NotificationState, QuietHours,
    RetainedLogView, ReviewAcknowledgeResult, ReviewState, ReviewSubject, SemanticChange,
    VisitAcknowledgeResult,
};
use kr_protocol::attention_rule::{ADAPTER_ESCALATION_MS, REMINDER_INTERVAL_MS, RULES, rule};
use kr_protocol::identity::{ProcessStartIdentity, ProcessStartSource};
use kr_protocol::ids::{
    ActorId, AgentTurnId, ApprovalRequestId, ChangeSetId, GrantId, PluginId, QuestionId, SessionId,
    WorkflowId, WorkflowRunId,
};
use kr_protocol::scalars::{Nullable, TimestampMs, U64, Uuid};

/// More review subjects than any page returns, for a test that the table keeps every one of them.
const MANY_SUBJECTS: usize = 510;

/// A wall-clock moment at noon UTC, so a quiet window either side of it is unambiguous.
const NOON: u64 = 12 * 60 * 60 * 1_000;

fn actor(name: &str) -> ActorId {
    ActorId::new(name).expect("an actor identifier")
}

fn session(byte: u8) -> SessionId {
    SessionId::new(Uuid::from_bytes([byte; 16]))
}

fn question(byte: u8) -> QuestionId {
    QuestionId::new(Uuid::from_bytes([byte; 16]))
}

/// One question per index, distinct however many are asked for.
fn nth_question(index: usize) -> QuestionId {
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&u64::try_from(index).expect("a small index").to_be_bytes());
    QuestionId::new(Uuid::from_bytes(bytes))
}

/// The boot every reading in these tests is taken in, unless the test is about two of them.
fn boot() -> kr_attention::time::BootMark {
    kr_attention::time::BootMark::from_bytes([7; 16])
}

/// A second boot, for the tests that are about what an interval may not be measured across.
fn next_boot() -> kr_attention::time::BootMark {
    kr_attention::time::BootMark::from_bytes([9; 16])
}

fn reading(continuous_ms: u64) -> HostReading {
    HostReading::new(boot(), continuous_ms, NOON + continuous_ms, true)
}

/// A process as the kernel would describe it, for a test that opens a store.
fn process(number: u64) -> ProcessStartIdentity {
    ProcessStartIdentity::new(number, ProcessStartSource::LinuxProcStat, 1_000 + number)
}

/// What a host that cannot ask about a process answers.
///
/// Most of these tests are not about liveness, and this is the answer that leaves the claim's own
/// lease to decide, which is what the tests before this rule existed were written against.
const UNKNOWN: &dyn Fn(&ProcessStartIdentity) -> Liveness = &unknown;

fn unknown(_: &ProcessStartIdentity) -> Liveness {
    Liveness::Unknown
}

/// What a host that can see a process has gone answers.
const ENDED: &dyn Fn(&ProcessStartIdentity) -> Liveness = &ended;

fn ended(_: &ProcessStartIdentity) -> Liveness {
    Liveness::Ended
}

/// What a host that can see the process is still running answers.
const RUNNING: &dyn Fn(&ProcessStartIdentity) -> Liveness = &running;

fn running(_: &ProcessStartIdentity) -> Liveness {
    Liveness::Running
}

/// The opener the tests that are not about ownership use.
fn opener() -> Claimant<'static> {
    Claimant::new(process(1), UNKNOWN)
}

/// Builds an event `at_ms` after noon, so every recorded moment and every reading are on one
/// clock. A host records an event and reads its own wall clock from the same source; a fixture
/// that mixed two scales would make a five-minute interval look like half a day.
fn event(source: AttentionSource, sequence: u64, at_ms: u64, kind: EventKind) -> SourceEvent {
    SourceEvent::new(
        EventCursor::in_session(session(1), source, sequence),
        TimestampMs::new(NOON + at_ms),
        kind,
    )
}

fn approval(sequence: u64, at_ms: u64, request: &str) -> SourceEvent {
    event(
        AttentionSource::Receipts,
        sequence,
        at_ms,
        EventKind::ApprovalRequested {
            request_id: ApprovalRequestId::new(request).expect("an identifier"),
            session_id: session(1),
            summary: "write /etc/hosts".to_owned(),
        },
    )
}

fn approval_resolved(sequence: u64, at_ms: u64, request: &str) -> SourceEvent {
    event(
        AttentionSource::Receipts,
        sequence,
        at_ms,
        EventKind::ApprovalResolved {
            request_id: ApprovalRequestId::new(request).expect("an identifier"),
            session_id: session(1),
        },
    )
}

fn command(sequence: u64, at_ms: u64, line: &str, exit_code: i32) -> SourceEvent {
    event(
        AttentionSource::Receipts,
        sequence,
        at_ms,
        EventKind::CommandCompleted {
            session_id: session(1),
            command: line.to_owned(),
            exit_code,
        },
    )
}

fn pending_question(
    sequence: u64,
    at_ms: u64,
    id: QuestionId,
    verified: bool,
    pending_since_ms: u64,
) -> SourceEvent {
    event(
        AttentionSource::Questions,
        sequence,
        at_ms,
        EventKind::QuestionPending {
            question_id: id,
            session_id: session(1),
            verified,
            pending_since_ms: TimestampMs::new(NOON + pending_since_ms),
            // The producer vouched for the clock it stamped the moment on, which is what lets the
            // wait be measured from there. The tests about a clock nobody vouched for say so.
            pending_since_anchor: Some(kr_attention::time::Anchor::new(boot(), 0)),
            summary: "which branch?".to_owned(),
        },
    )
}

fn notice(sequence: u64, at_ms: u64, body: &str, lease_held: bool) -> SourceEvent {
    event(
        AttentionSource::HostEvents,
        sequence,
        at_ms,
        EventKind::ApplicationNotice {
            session_id: session(1),
            notice: ApplicationNotice {
                id: None,
                title: None,
                body: body.to_owned(),
                lease_held,
                fingerprint: Some(fingerprint(body)),
            },
        },
    )
}

fn adapter_failed(sequence: u64, at_ms: u64) -> SourceEvent {
    event(
        AttentionSource::Semantic,
        sequence,
        at_ms,
        EventKind::AdapterFailed {
            plugin_id: PluginId::new("git").expect("an identifier"),
            session_id: Some(session(1)),
            detail: "the helper exited".to_owned(),
        },
    )
}

/// The key one rule and one subject land on, derived the way the engine derives it.
fn key(attention: &Attention, id: AttentionRule, subject: &Subject) -> AttentionKey {
    attention
        .key_for(id, subject)
        .expect("the store is this owner's")
}

/// Takes every outstanding announcement and settles it, which is what a delivery consumer does
/// once it has recorded one durably. Until that happens the inbox holds the item the decision
/// belongs to, so a test about the bound settles first.
fn deliver(attention: &mut Attention) {
    let taken: Vec<_> = attention
        .take_announcements(&|_| true)
        .expect("the store is this owner's")
        .into_iter()
        .map(|one| (one.key, one.number))
        .collect();
    attention
        .settle_announcements(&taken)
        .expect("the store records the settlements");
}

/// The body of the notice this index raises, so a key and its event agree.
fn notice_body(sequence: u64) -> String {
    if sequence == 1 {
        "the first notice".to_owned()
    } else {
        format!("notice {sequence}")
    }
}

/// The key an unidentified notice of session one lands on.
fn notice_key(attention: &Attention, body: &str) -> AttentionKey {
    key(
        attention,
        AttentionRule::ApplicationNotice,
        &Subject::notice_fingerprint(session(1), &fingerprint(body)),
    )
}

/// The fingerprint a session makes of a notice's subject. A session keys it under a secret of
/// its own; any fixed digest stands in for that here, because the engine derives the item's key
/// from whatever fingerprint it is given.
fn fingerprint(body: &str) -> Fingerprint {
    use sha2::Digest as _;
    Fingerprint::from_bytes(sha2::Sha256::digest(body.as_bytes()).into())
}

/// The subject a pending approval of session one is keyed on.
fn approval_subject(request: &str) -> Subject {
    Subject::approval(session(1), &request)
}

/// Session one, as the origin of the records these tests feed.
fn one() -> Origin {
    Origin::Session(session(1))
}

/// Every origin read to the end, which is what a test that feeds its events in order has done.
fn all_read(_: &Origin) -> Option<u64> {
    Some(u64::MAX)
}

/// What changed since a visit, in the shape these tests read it.
struct Seen {
    from_cursor: u64,
    to_cursor: u64,
    changes: Vec<SemanticChange>,
    omitted: Vec<AttentionGap>,
    more: bool,
    views: Vec<RetainedLogView>,
}

/// The owner's calls, in the shape these tests make them: every origin read, one session, every
/// acknowledgement at the revision an item stands at.
trait AsOwner {
    fn tick_all(&mut self, reading: HostReading) -> kr_attention::Result<Vec<Outcome>>;
    fn inbox_as(
        &self,
        actor: &ActorId,
        include_acknowledged: bool,
        content: Content,
    ) -> kr_attention::Result<Vec<AttentionItem>>;
    fn read_as(
        &self,
        actor: &ActorId,
        params: &AttentionReadParams,
        reading: HostReading,
        content: Content,
    ) -> kr_attention::Result<AttentionReadResult>;
    fn acknowledge_keys(
        &mut self,
        actor: &ActorId,
        keys: &[AttentionKey],
        reading: HostReading,
    ) -> kr_attention::Result<AttentionAcknowledgeResult>;
    fn review_as(
        &mut self,
        actor: &ActorId,
        subject: &ReviewSubject,
        version: u64,
        reading: HostReading,
    ) -> kr_attention::Result<ReviewAcknowledgeResult>;
    fn visit_as(
        &mut self,
        actor: &ActorId,
        cursor: u64,
        views: Vec<LogViewState>,
    ) -> kr_attention::Result<VisitAcknowledgeResult>;
    fn changed_as(
        &self,
        actor: &ActorId,
        max_changes: u64,
        oldest_output_cursor: u64,
        content: Content,
    ) -> kr_attention::Result<Seen>;
    fn reviews_as(
        &self,
        actor: &ActorId,
        session: SessionId,
        after: Option<&ReviewSubject>,
        max: u64,
    ) -> kr_attention::Result<(Vec<ReviewState>, bool)>;
}

impl AsOwner for Attention {
    fn tick_all(&mut self, reading: HostReading) -> kr_attention::Result<Vec<Outcome>> {
        self.tick(reading, &all_read)
    }

    fn inbox_as(
        &self,
        actor: &ActorId,
        include_acknowledged: bool,
        _content: Content,
    ) -> kr_attention::Result<Vec<AttentionItem>> {
        self.inbox(actor, &Viewer::Owner, include_acknowledged)
    }

    fn read_as(
        &self,
        actor: &ActorId,
        params: &AttentionReadParams,
        reading: HostReading,
        content: Content,
    ) -> kr_attention::Result<AttentionReadResult> {
        Ok(self
            .read(actor, &Viewer::Owner, params, reading, content)?
            .result)
    }

    fn acknowledge_keys(
        &mut self,
        actor: &ActorId,
        keys: &[AttentionKey],
        reading: HostReading,
    ) -> kr_attention::Result<AttentionAcknowledgeResult> {
        let items: Vec<AttentionItemRevision> = keys
            .iter()
            .map(|key| AttentionItemRevision {
                key: key.clone(),
                revision: U64::new(
                    self.engine()
                        .ok()
                        .and_then(|engine| engine.item(key).map(|item| item.revision))
                        .unwrap_or_default(),
                ),
            })
            .collect();
        self.acknowledge(actor, &Viewer::Owner, &items, reading)
    }

    fn review_as(
        &mut self,
        actor: &ActorId,
        subject: &ReviewSubject,
        version: u64,
        reading: HostReading,
    ) -> kr_attention::Result<ReviewAcknowledgeResult> {
        self.acknowledge_review(actor, &Viewer::Owner, subject, version, reading)
    }

    fn visit_as(
        &mut self,
        actor: &ActorId,
        cursor: u64,
        views: Vec<LogViewState>,
    ) -> kr_attention::Result<VisitAcknowledgeResult> {
        self.acknowledge_visit(actor, &Viewer::Owner, session(1), cursor, views)
    }

    fn changed_as(
        &self,
        actor: &ActorId,
        max_changes: u64,
        oldest_output_cursor: u64,
        content: Content,
    ) -> kr_attention::Result<Seen> {
        let page = self.changed(
            actor,
            &Viewer::Owner,
            session(1),
            max_changes,
            oldest_output_cursor,
            content,
        )?;
        Ok(Seen {
            from_cursor: page.result.from_cursor.get(),
            to_cursor: page.result.to_cursor.get(),
            changes: page.result.changes,
            omitted: page.result.omitted,
            more: page.result.more,
            views: page.result.views,
        })
    }

    fn reviews_as(
        &self,
        actor: &ActorId,
        session: SessionId,
        after: Option<&ReviewSubject>,
        max: u64,
    ) -> kr_attention::Result<(Vec<ReviewState>, bool)> {
        self.review_states(actor, &Viewer::Owner, Some(session), after, max)
    }
}

fn raised(outcomes: &[Outcome]) -> BTreeSet<AttentionRule> {
    outcomes
        .iter()
        .filter_map(|outcome| match outcome {
            Outcome::Raised { rule, .. } => Some(*rule),
            _ => None,
        })
        .collect()
}

fn notified(outcomes: &[Outcome]) -> Vec<&AttentionKey> {
    outcomes
        .iter()
        .filter_map(|outcome| match outcome {
            Outcome::Notified { key, .. } | Outcome::Released { key, .. } => Some(key),
            _ => None,
        })
        .collect()
}

fn engine() -> Attention {
    Attention::in_memory(reading(0), &opener()).expect("an in-memory feature store")
}

fn whole_inbox(attention: &Attention) -> Vec<AttentionItem> {
    attention
        .inbox_as(&actor("local:501"), true, Content::Whole)
        .expect("the store is this owner's")
}

/// Every review subject of one session, as one page the bound admits.
fn review_states(attention: &Attention, who: &str, in_session: SessionId) -> Vec<ReviewState> {
    attention
        .reviews_as(&actor(who), in_session, None, MAX_REVIEW_SUBJECTS)
        .expect("a page that starts at the oldest is never a continuation")
        .0
}

// ----- The rule set ------------------------------------------------------------------------

/// KR-REQ-25.01: every rule in the set is raised by the typed event it covers, and the idle
/// reminder, the one rule a timer raises, by the clock.
#[test]
fn every_rule_in_the_set_is_raised_by_the_typed_event_it_covers() {
    let mut attention = engine();
    let mut seen = BTreeSet::new();
    let mut at = 0;
    let events = vec![
        approval(1, 1_000, "req-1"),
        command(2, 2_000, "cargo test", 101),
        pending_question(1, 3_000, question(9), true, 3_000),
        event(
            AttentionSource::Questions,
            2,
            3_500,
            EventKind::ItemPending {
                question_id: question(10),
                session_id: session(1),
            },
        ),
        event(
            AttentionSource::Semantic,
            1,
            4_000,
            EventKind::TurnCompleted {
                session_id: session(1),
                turn_id: AgentTurnId::new("turn-1").expect("an identifier"),
                version: 1,
                change_set: None,
                summary: "rewrote the parser".to_owned(),
            },
        ),
        adapter_failed(2, 5_000),
        event(
            AttentionSource::Semantic,
            3,
            6_000,
            EventKind::HostContactLost {
                detail: "the relay closed".to_owned(),
            },
        ),
        notice(1, 7_000, "build finished", false),
        SourceEvent::new(
            EventCursor::new(AttentionSource::Automation, 4),
            TimestampMs::new(NOON + 8_000),
            EventKind::AutomationPaused {
                subject: AttentionAutomationSubject::Workflow {
                    workflow_id: WorkflowId::new(Uuid::from_bytes([4; 16])),
                    revision: U64::new(2),
                },
                reason: "max_concurrent_runs".to_owned(),
                grant_id: Some(GrantId::new(Uuid::from_bytes([5; 16]))),
            },
        ),
        SourceEvent::new(
            EventCursor::new(AttentionSource::Automation, 5),
            TimestampMs::new(NOON + 8_500),
            EventKind::AutomationNotice {
                run_id: WorkflowRunId::new(Uuid::from_bytes([6; 16])),
                node_id: "build".to_owned(),
                subject: AttentionAutomationSubject::Workflow {
                    workflow_id: WorkflowId::new(Uuid::from_bytes([4; 16])),
                    revision: U64::new(2),
                },
                summary: "the build is done".to_owned(),
                grant_id: Some(GrantId::new(Uuid::from_bytes([5; 16]))),
            },
        ),
        SourceEvent::new(
            EventCursor::new(AttentionSource::Authority, 1_700_000_000_000),
            TimestampMs::new(NOON + 9_000),
            EventKind::AuthorityFeedRemoved,
        ),
    ];
    for source in events {
        at += 60_001;
        let outcomes = attention
            .apply(&source, reading(at))
            .expect("the store records the decision");
        seen.extend(raised(&outcomes));
    }
    // The idle reminder is the one rule a timer raises rather than an event.
    let outcomes = attention
        .tick_all(reading(at + IDLE_REMINDER_MS))
        .expect("the store records the decision");
    seen.extend(raised(&outcomes));

    // The rules no event of this test covers: the two a later release raises, which this one only
    // reads and lists, and the one the worker's agent signals raise, which an event of its own
    // reaches.
    let expected: BTreeSet<_> = RULES
        .iter()
        .map(|rule| rule.id)
        .filter(|id| {
            ![
                "attention.receipt_uncertain",
                "attention.receipts_gap",
                "attention.agent_waiting",
            ]
            .contains(&id.as_str())
        })
        .collect();
    assert_eq!(seen, expected, "every rule in the set was exercised");
}

/// The event of an agent that begins to wait, from a worker's record of its hook's signal.
fn agent_waiting(sequence: u64, at_ms: u64) -> SourceEvent {
    event(
        AttentionSource::HostEvents,
        sequence,
        at_ms,
        EventKind::AgentWaiting {
            session_id: session(1),
            pid: 41,
            start_value: 9,
            source: "aa".to_owned(),
            product: "Claude Code".to_owned(),
        },
    )
}

/// A prompt that nobody answers is announced when it is raised and twice more at the rule's
/// interval, and the third repeat does not come however long the prompt stands.
#[test]
fn the_third_repeat_of_a_waiting_agent_does_not_come() {
    let mut attention = engine();
    let first = attention
        .apply(&agent_waiting(1, 1_000), reading(0))
        .expect("the store records the decision");
    let mut announced = notified(&first).len();
    // The count of ticks is bound: a program that announced for ever fails the assertion below.
    for step in 1..=12 {
        let outcomes = attention
            .tick_all(reading(step * REMINDER_INTERVAL_MS))
            .expect("the store records the decision");
        announced += notified(&outcomes).len();
    }
    assert_eq!(
        announced,
        1 + usize::try_from(kr_protocol::attention_rule::AGENT_WAITING_REPEATS)
            .expect("a small count"),
        "the first announcement and two repeats, and no more"
    );
    assert_eq!(whole_inbox(&attention).len(), 1, "the item still stands");
}

/// A person's local input ends the pushes of a wait that stands: what is waiting to be taken and
/// every repeat after it go to the terminal's holder, and the item stays in the inbox.
#[test]
fn local_input_ends_the_pushes_of_a_wait_that_stands() {
    let mut attention = engine();
    attention
        .apply(&agent_waiting(1, 1_000), reading(0))
        .expect("the store records the decision");
    attention
        .apply(
            &event(
                AttentionSource::HostEvents,
                2,
                2_000,
                EventKind::AgentAttended {
                    session_id: session(1),
                    pid: 41,
                    start_value: 9,
                    source: "aa".to_owned(),
                },
            ),
            reading(1_000),
        )
        .expect("the store records the decision");
    let taken = attention
        .take_announcements(&|_| true)
        .expect("the store is this owner's");
    assert_eq!(taken.len(), 1);
    assert_eq!(taken[0].routing, AttentionRouting::LeaseHolder);
    assert!(taken[0].is_agent_signal());
    deliver(&mut attention);
    attention
        .tick_all(reading(REMINDER_INTERVAL_MS))
        .expect("the store records the decision");
    let repeated = attention
        .take_announcements(&|_| true)
        .expect("the store is this owner's");
    assert!(
        repeated
            .iter()
            .all(|one| one.routing == AttentionRouting::LeaseHolder),
        "a repeat after the input is not for a phone"
    );
    assert_eq!(whole_inbox(&attention).len(), 1, "the wait stands");
}

/// A finished turn that an agent's signal raised is the review rule's item, worded by the host,
/// and it is pushed unless a person is typing at an attached terminal.
#[test]
fn a_finished_turn_is_not_pushed_while_a_person_types_at_an_attached_terminal() {
    for (at_terminal, expected) in [
        (false, AttentionRouting::OwnerPolicy),
        (true, AttentionRouting::LeaseHolder),
    ] {
        let mut attention = engine();
        attention
            .apply(
                &event(
                    AttentionSource::HostEvents,
                    1,
                    1_000,
                    EventKind::AgentDone {
                        session_id: session(1),
                        turn_id: kr_protocol::ids::AgentTurnId::new("signal-1").expect("an id"),
                        version: 1,
                        at_terminal,
                        product: String::new(),
                    },
                ),
                reading(0),
            )
            .expect("the store records the decision");
        let taken = attention
            .take_announcements(&|_| true)
            .expect("the store is this owner's");
        assert_eq!(taken.len(), 1, "at_terminal {at_terminal}");
        assert_eq!(taken[0].rule, AttentionRule::ReviewReady);
        assert!(taken[0].is_agent_signal());
        assert_eq!(taken[0].routing, expected, "at_terminal {at_terminal}");
    }
}

/// An agent that begins to wait raises one urgent item named by the host's own words, a second
/// conversation of the same program raises another, and a settle ends only the item it names.
#[test]
fn a_waiting_agent_raises_an_urgent_item_and_its_settle_ends_that_item_alone() {
    let waiting = |sequence: u64, source: &str, product: &str| {
        event(
            AttentionSource::HostEvents,
            sequence,
            sequence * 1_000,
            EventKind::AgentWaiting {
                session_id: session(1),
                pid: 41,
                start_value: 9,
                source: source.to_owned(),
                product: product.to_owned(),
            },
        )
    };
    let settled = |sequence: u64, source: &str| {
        event(
            AttentionSource::HostEvents,
            sequence,
            sequence * 1_000,
            EventKind::AgentSettled {
                session_id: session(1),
                pid: 41,
                start_value: 9,
                source: source.to_owned(),
                went_on: false,
            },
        )
    };
    let mut attention = engine();
    let outcomes = attention
        .apply(&waiting(1, "aa", "Claude Code"), reading(1_000))
        .expect("the store records the decision");
    assert_eq!(
        raised(&outcomes),
        BTreeSet::from([AttentionRule::AgentWaiting])
    );
    let item = whole_inbox(&attention);
    assert_eq!(item.len(), 1);
    assert_eq!(item[0].rule, AttentionRule::AgentWaiting);
    assert_eq!(
        item[0].level,
        kr_protocol::attention::AttentionLevel::Urgent
    );
    attention
        .apply(&waiting(2, "bb", "Claude Code"), reading(2_000))
        .expect("the store records the decision");
    assert_eq!(
        whole_inbox(&attention).len(),
        2,
        "another conversation, another item"
    );
    attention
        .apply(&settled(3, "aa"), reading(3_000))
        .expect("the store records the decision");
    assert_eq!(
        whole_inbox(&attention).len(),
        1,
        "the settle ends the item of its own conversation and no other"
    );
    attention
        .apply(&settled(4, "bb"), reading(4_000))
        .expect("the store records the decision");
    assert!(whole_inbox(&attention).is_empty());
    attention
        .apply(&settled(5, "cc"), reading(5_000))
        .expect("a settle of an item nobody raised is no fault");
}

/// A wait that stands when its session closes ends with it, as an approval does, though no settle
/// row ever came: the worker of a session that was killed writes none. What had been decided to
/// announce is not left to be taken, nothing more of the session is read, and another session's
/// wait stands.
#[test]
fn a_waiting_agent_ends_with_its_session_when_no_settle_row_ever_came() {
    let waiting = |in_session: u8, sequence: u64| {
        SourceEvent::new(
            EventCursor::in_session(session(in_session), AttentionSource::HostEvents, sequence),
            TimestampMs::new(NOON + sequence * 1_000),
            EventKind::AgentWaiting {
                session_id: session(in_session),
                pid: 41,
                start_value: 9,
                source: "aa".to_owned(),
                product: "Claude Code".to_owned(),
            },
        )
    };
    let mut attention = engine();
    for in_session in [1, 2] {
        attention
            .apply(&waiting(in_session, 1), reading(1_000))
            .expect("the store records the decision");
    }
    assert_eq!(whole_inbox(&attention).len(), 2, "a wait in each session");

    let outcomes = attention
        .finalise(session(1), reading(2_000))
        .expect("the store records the end");
    let ended = outcomes
        .iter()
        .filter(|outcome| matches!(outcome, Outcome::Ended { .. }))
        .count();
    assert_eq!(ended, 1, "the wait of the closed session ends with it");
    let left = whole_inbox(&attention);
    assert_eq!(left.len(), 1, "the other session's wait stands");
    assert_eq!(left[0].session_id.0, Some(session(2)));
    let to_take = attention
        .take_announcements(&|_| true)
        .expect("the announcements");
    assert!(
        to_take
            .iter()
            .all(|announcement| announcement.session_id != Some(session(1))),
        "nothing of the closed session is left to push"
    );
    assert_eq!(to_take.len(), 1, "the other session's push is still owed");

    let late = attention
        .apply(&waiting(1, 2), reading(3_000))
        .expect("the store records the decision");
    assert!(
        late.is_empty(),
        "a later row of a closed session changes nothing"
    );
    assert_eq!(whole_inbox(&attention).len(), 1);
}

/// The event of an agent that begins to wait in session one, naming `product`.
fn agent_waiting_of(sequence: u64, product: &str) -> SourceEvent {
    event(
        AttentionSource::HostEvents,
        sequence,
        sequence * 1_000,
        EventKind::AgentWaiting {
            session_id: session(1),
            pid: 41,
            start_value: 9,
            source: "aa".to_owned(),
            product: product.to_owned(),
        },
    )
}

/// The event of a turn that an agent finished in session `in_session`, as the record's row
/// number `sequence` says.
fn agent_done_in(in_session: u8, sequence: u64, product: &str) -> SourceEvent {
    SourceEvent::new(
        EventCursor::in_session(session(in_session), AttentionSource::HostEvents, sequence),
        TimestampMs::new(NOON + sequence * 1_000),
        EventKind::AgentDone {
            session_id: session(in_session),
            turn_id: AgentTurnId::new(format!("signal-{sequence}")).expect("an identifier"),
            version: sequence,
            at_terminal: false,
            product: product.to_owned(),
        },
    )
}

/// The event of the next turn beginning, or of a turn cut short: the record settles, and the agent
/// went on.
fn agent_settled_of(sequence: u64) -> SourceEvent {
    settled_with(sequence, true)
}

/// The event of the record ending because the program left the foreground or ended: the record
/// settles, and nothing shows the agent went on.
fn agent_record_ended_of(sequence: u64) -> SourceEvent {
    settled_with(sequence, false)
}

fn settled_with(sequence: u64, went_on: bool) -> SourceEvent {
    event(
        AttentionSource::HostEvents,
        sequence,
        sequence * 1_000,
        EventKind::AgentSettled {
            session_id: session(1),
            pid: 41,
            start_value: 9,
            source: "aa".to_owned(),
            went_on,
        },
    )
}

/// The event of a person's local input reaching the session of a wait.
fn agent_attended_of(sequence: u64) -> SourceEvent {
    event(
        AttentionSource::HostEvents,
        sequence,
        sequence * 1_000,
        EventKind::AgentAttended {
            session_id: session(1),
            pid: 41,
            start_value: 9,
            source: "aa".to_owned(),
        },
    )
}

/// The worker's own record of a turn that ended in session one, which is review work of another
/// source than an agent's signal.
fn worker_turn(sequence: u64, turn: &str) -> SourceEvent {
    event(
        AttentionSource::HostEvents,
        sequence,
        sequence * 1_000,
        EventKind::TurnCompleted {
            session_id: session(1),
            turn_id: AgentTurnId::new(turn).expect("an identifier"),
            version: sequence,
            change_set: None,
            summary: String::new(),
        },
    )
}

/// The lines of the inbox's items of one rule, in the order the inbox is read.
fn lines_of(attention: &Attention, id: AttentionRule) -> Vec<String> {
    whole_inbox(attention)
        .into_iter()
        .filter(|item| item.rule == id)
        .map(|item| item.summary.0.unwrap_or_default())
        .collect()
}

/// The key of the item that the signal row number `sequence` raised for a finished turn.
fn finished_turn_key(attention: &Attention, sequence: u64) -> AttentionKey {
    key(
        attention,
        AttentionRule::ReviewReady,
        &Subject::turn(session(1), &format!("signal-{sequence}")),
    )
}

/// An agent's item says a whole sentence: the product's name where the host's table knows it and
/// "An agent" where it does not, for a wait and for a finished turn, and never an empty line.
#[test]
fn an_agents_items_say_a_whole_sentence_and_never_an_empty_line() {
    for (product, who) in [
        ("Claude Code", "Claude Code"),
        ("Codex", "Codex"),
        ("", "An agent"),
    ] {
        let mut waiting = engine();
        waiting
            .apply(&agent_waiting_of(1, product), reading(1_000))
            .expect("the store records the decision");
        assert_eq!(
            lines_of(&waiting, AttentionRule::AgentWaiting),
            [format!("{who} needs you")],
            "a wait of {product:?}"
        );

        let mut done = engine();
        done.apply(&agent_done_in(1, 1, product), reading(1_000))
            .expect("the store records the decision");
        assert_eq!(
            lines_of(&done, AttentionRule::ReviewReady),
            [format!("{who} finished a turn")],
            "a finished turn of {product:?}"
        );
    }
}

/// A finished turn that an agent's signal raised ends at the next signal of its session that shows
/// the agent went on (a turn begins or is cut short, a wait begins, a person's input arrives), and
/// nothing else ends with it.
#[test]
fn a_finished_turn_ends_at_the_next_signal_and_nothing_else_does() {
    let mut attention = engine();
    attention
        .apply(&approval(1, 500, "write"), reading(500))
        .expect("the store records the decision");
    attention
        .apply(&agent_done_in(1, 1, "Claude Code"), reading(1_000))
        .expect("the store records the decision");
    let done = finished_turn_key(&attention, 1);
    let outcomes = attention
        .apply(&agent_settled_of(2), reading(2_000))
        .expect("the store records the decision");
    assert_eq!(
        outcomes,
        [Outcome::Resolved { key: done }],
        "the turn ends, and the settle ends no other item"
    );
    let left = whole_inbox(&attention);
    assert_eq!(left.len(), 1, "the approval beside it stands");
    assert_eq!(left[0].rule, AttentionRule::PendingApproval);

    let next_signals = [
        (
            "the next turn begins or is cut short",
            agent_settled_of(2),
            0,
        ),
        (
            "a wait begins, and its item is the one card that stands",
            agent_waiting_of(2, "Claude Code"),
            1,
        ),
        ("a person's input arrives", agent_attended_of(2), 0),
        (
            "another turn finishes, and its item is the newer",
            agent_done_in(1, 2, "Claude Code"),
            1,
        ),
    ];
    // The lines of the items that belong to session two.
    let session_two = |attention: &Attention| -> Vec<String> {
        whole_inbox(attention)
            .into_iter()
            .filter(|item| item.session_id.0 == Some(session(2)))
            .map(|item| item.summary.0.unwrap_or_default())
            .collect()
    };
    for (what, next, standing) in next_signals {
        let mut attention = engine();
        // Another session's finished turn: a signal of session one is not its signal.
        attention
            .apply(&agent_done_in(2, 1, "Codex"), reading(500))
            .expect("the store records the decision");
        attention
            .apply(&agent_done_in(1, 1, "Claude Code"), reading(1_000))
            .expect("the store records the decision");
        assert_eq!(
            whole_inbox(&attention).len(),
            2,
            "a done of session one leaves session two's finished turn standing"
        );
        let outcomes = attention
            .apply(&next, reading(2_000))
            .expect("the store records the decision");
        assert!(
            outcomes.contains(&Outcome::Resolved {
                key: finished_turn_key(&attention, 1)
            }),
            "{what}: the finished turn ends"
        );
        assert_eq!(
            session_two(&attention),
            ["Codex finished a turn"],
            "{what}: session two's finished turn survives a signal of session one"
        );
        assert_eq!(whole_inbox(&attention).len(), standing + 1, "{what}");
    }

    // The end of the record ends no finished turn, in either session.
    let mut attention = engine();
    attention
        .apply(&agent_done_in(2, 1, "Codex"), reading(500))
        .expect("the store records the decision");
    attention
        .apply(&agent_done_in(1, 1, "Claude Code"), reading(1_000))
        .expect("the store records the decision");
    attention
        .apply(&agent_record_ended_of(2), reading(2_000))
        .expect("the store records the decision");
    assert_eq!(
        session_two(&attention),
        ["Codex finished a turn"],
        "the end of session one's record leaves session two's finished turn"
    );
    assert_eq!(
        whole_inbox(&attention).len(),
        2,
        "the end of the record ends neither turn"
    );
}

/// A turn that finished and one that finished after it are one item, the newer, and the push that
/// is owed is the newer's alone.
#[test]
fn one_finished_turn_at_most_stands_for_an_agent() {
    let mut attention = engine();
    for sequence in 1..=3 {
        attention
            .apply(
                &agent_done_in(1, sequence, "Claude Code"),
                reading(sequence * 1_000),
            )
            .expect("the store records the decision");
    }
    let items = whole_inbox(&attention);
    assert_eq!(items.len(), 1, "one item at most stands for the agent");
    assert_eq!(items[0].key, finished_turn_key(&attention, 3), "the newer");
    let taken = attention
        .take_announcements(&|_| true)
        .expect("the store is this owner's");
    assert_eq!(taken.len(), 1, "the older turns' pushes went with them");
    assert_eq!(taken[0].key, items[0].key);
}

/// A finished turn stands when the agent's record ends right after it, as a program that exits at
/// once after its turn makes it: its notice is the only one the person gets, and the announcement
/// is still there to take. The control is the next turn beginning, or a turn cut short, which
/// shows the agent went on and ends it.
#[test]
fn a_finished_turn_stands_when_the_agents_record_ends() {
    let mut attention = engine();
    attention
        .apply(&agent_done_in(1, 1, "Claude Code"), reading(1_000))
        .expect("the store records the decision");
    let done = finished_turn_key(&attention, 1);
    let outcomes = attention
        .apply(&agent_record_ended_of(2), reading(2_000))
        .expect("the store records the decision");
    assert!(
        outcomes.is_empty(),
        "the end of the record ends no finished turn: {outcomes:?}"
    );
    assert_eq!(
        lines_of(&attention, AttentionRule::ReviewReady),
        ["Claude Code finished a turn"]
    );
    let taken = attention
        .take_announcements(&|_| true)
        .expect("the store is this owner's");
    assert_eq!(taken.len(), 1, "the push is still owed");
    assert_eq!(taken[0].key, done);

    let outcomes = attention
        .apply(&agent_settled_of(3), reading(3_000))
        .expect("the store records the decision");
    assert_eq!(
        outcomes,
        [Outcome::Resolved { key: done }],
        "the control: a turn that begins, or is cut short, ends it"
    );
}

/// The end of a finished turn's item is the end of the inbox's card and nothing more: the turn's
/// review state stands as it was, and a person can still review it.
#[test]
fn the_review_state_of_a_finished_turn_is_unchanged_after_its_item_ended() {
    let mut attention = engine();
    attention
        .apply(&agent_done_in(1, 1, "Claude Code"), reading(1_000))
        .expect("the store records the decision");
    let before = review_states(&attention, "local:501", session(1));
    assert_eq!(before.len(), 1, "the turn is review work");

    let outcomes = attention
        .apply(&agent_settled_of(2), reading(2_000))
        .expect("the store records the decision");
    assert_eq!(
        outcomes,
        [Outcome::Resolved {
            key: finished_turn_key(&attention, 1)
        }],
        "the item ended"
    );
    assert_eq!(
        review_states(&attention, "local:501", session(1)),
        before,
        "the turn's review state did not move"
    );
}

/// An event of the environment's: a completed turn that names a session and belongs to none of
/// its records, which is review work of another source than an agent's signal.
fn environment_turn() -> SourceEvent {
    SourceEvent::new(
        EventCursor::new(AttentionSource::Semantic, 1),
        TimestampMs::new(NOON + 1_000),
        EventKind::TurnCompleted {
            session_id: session(1),
            turn_id: AgentTurnId::new("turn-2").expect("an identifier"),
            version: 1,
            change_set: None,
            summary: "Renamed the parser's entry points".to_owned(),
        },
    )
}

/// A finished turn that a signal raised ends when its session closes, as a wait does, though no
/// later row came. The worker's own record of a turn stays: finished work outlives its session,
/// and so does an event of the environment's. Another session's finished turn stands.
#[test]
fn a_finished_turn_ends_with_its_session_and_the_workers_own_turn_stays() {
    let mut attention = engine();
    attention
        .apply(&worker_turn(1, "turn-1"), reading(1_000))
        .expect("the store records the decision");
    attention
        .apply(&agent_done_in(1, 2, "Claude Code"), reading(2_000))
        .expect("the store records the decision");
    attention
        .apply(&agent_done_in(2, 1, "Codex"), reading(3_000))
        .expect("the store records the decision");
    attention
        .apply(&environment_turn(), reading(3_500))
        .expect("the store records the decision");
    assert_eq!(lines_of(&attention, AttentionRule::ReviewReady).len(), 4);

    let outcomes = attention
        .finalise(session(1), reading(4_000))
        .expect("the store records the end");
    assert_eq!(
        outcomes,
        [Outcome::Ended {
            key: finished_turn_key(&attention, 2)
        }],
        "the signal's turn ends with its session, and nothing else does"
    );
    assert_eq!(
        whole_inbox(&attention).len(),
        3,
        "the worker's turn of the closed session, the environment's turn and the other session's \
         turn stand"
    );
    assert!(
        whole_inbox(&attention)
            .iter()
            .any(|item| item.session_id.0 == Some(session(2))),
        "the other session's finished turn stands"
    );
}

/// An item of the review rule from another source than an agent's signal stands through every
/// signal: the worker's own record of a turn, and an event of the environment's.
#[test]
fn an_item_of_the_review_rule_from_another_source_stands_through_an_agents_signals() {
    let mut attention = engine();
    attention
        .apply(&worker_turn(1, "turn-1"), reading(1_000))
        .expect("the store records the decision");
    attention
        .apply(&environment_turn(), reading(1_000))
        .expect("the store records the decision");
    let standing: BTreeSet<_> = whole_inbox(&attention)
        .into_iter()
        .map(|item| item.key)
        .collect();
    assert_eq!(standing.len(), 2);

    let signals = [
        agent_waiting_of(2, "Claude Code"),
        agent_attended_of(3),
        agent_settled_of(4),
        agent_done_in(1, 5, "Claude Code"),
        agent_settled_of(6),
        agent_done_in(1, 7, ""),
    ];
    for signal in signals {
        let sequence = signal.cursor.sequence;
        attention
            .apply(&signal, reading(sequence * 1_000))
            .expect("the store records the decision");
        let kept: BTreeSet<_> = whole_inbox(&attention)
            .into_iter()
            .map(|item| item.key)
            .filter(|key| standing.contains(key))
            .collect();
        assert_eq!(kept, standing, "after the signal of row {sequence}");
    }
    for announcement in attention
        .take_announcements(&|_| true)
        .expect("the store is this owner's")
        .iter()
        .filter(|announcement| standing.contains(&announcement.key))
    {
        assert!(
            !announcement.is_agent_signal(),
            "another source's item is not an agent's signal"
        );
    }
}

#[test]
fn a_command_that_succeeded_raises_nothing() {
    let mut attention = engine();
    let outcomes = attention
        .apply(&command(1, 1_000, "true", 0), reading(0))
        .expect("the store records the decision");
    assert!(outcomes.is_empty());
    assert!(whole_inbox(&attention).is_empty());
}

#[test]
fn a_condition_that_ends_leaves_the_inbox() {
    let mut attention = engine();
    attention
        .apply(&approval(1, 1_000, "req-1"), reading(0))
        .expect("the store records the decision");
    assert_eq!(whole_inbox(&attention).len(), 1);
    let outcomes = attention
        .apply(&approval_resolved(2, 2_000, "req-1"), reading(1_000))
        .expect("the store records the decision");
    assert!(matches!(outcomes.as_slice(), [Outcome::Resolved { .. }]));
    assert!(whole_inbox(&attention).is_empty());
}

#[test]
fn a_subject_a_key_cannot_carry_still_reaches_attention() {
    let mut attention = engine();
    let long = "cargo test ".repeat(200);
    attention
        .apply(&command(1, 1_000, "make\nall", 2), reading(0))
        .expect("the store records the decision");
    attention
        .apply(&command(2, 2_000, &long, 3), reading(61_000))
        .expect("the store records the decision");
    attention
        .apply(&notice(1, 3_000, &"body ".repeat(300), false), reading(0))
        .expect("the store records the decision");
    let items = whole_inbox(&attention);
    assert_eq!(items.len(), 3, "nothing was consumed and then dropped");
    for item in &items {
        // A session's text is not kept here, so nothing about its length can grow the store: the
        // item names the record, and whoever serves the text bounds it as it reads it.
        assert!(
            !item.summary.is_present(),
            "the store keeps none of the session's text"
        );
    }
    assert!(
        items
            .iter()
            .filter(|item| item.rule == AttentionRule::CommandFailed)
            .all(|item| item.key.as_str().contains(DERIVED_MARKER)),
        "a subject a key cannot carry is derived rather than refused"
    );
}

#[test]
fn a_record_no_rule_covers_moves_the_cursor_and_nothing_else() {
    let mut attention = engine();
    let outcomes = attention
        .apply(
            &event(AttentionSource::Receipts, 1, 1_000, EventKind::Observed),
            reading(0),
        )
        .expect("the store records the decision");
    assert!(outcomes.is_empty());
    assert_eq!(
        attention
            .engine()
            .expect("the store is this owner's")
            .consumed(one(), AttentionSource::Receipts),
        Some(1)
    );
    let next = attention
        .apply(&approval(2, 2_000, "req-1"), reading(1_000))
        .expect("the store records the decision");
    assert!(
        !next
            .iter()
            .any(|outcome| matches!(outcome, Outcome::GapRecorded { .. })),
        "a consumed record is not a gap: {next:?}"
    );
}

// ----- De-duplication ----------------------------------------------------------------------

#[test]
fn a_repeat_inside_the_sixty_second_window_is_counted_rather_than_announced() {
    let mut attention = engine();
    let first = attention
        .apply(&approval(1, 1_000, "req-1"), reading(0))
        .expect("the store records the decision");
    assert_eq!(notified(&first).len(), 1);

    let inside = attention
        .apply(&approval(2, 2_000, "req-1"), reading(59_999))
        .expect("the store records the decision");
    assert!(
        notified(&inside).is_empty(),
        "a repeat inside the window is not announced"
    );
    assert!(matches!(
        inside.as_slice(),
        [Outcome::Repeated { occurrences: 2, .. }]
    ));
    let item = whole_inbox(&attention).remove(0);
    assert_eq!(item.occurrences, U64::new(2));
    assert_eq!(item.notification, NotificationState::Suppressed);

    let outside = attention
        .apply(&approval(3, 3_000, "req-1"), reading(60_000))
        .expect("the store records the decision");
    assert_eq!(
        notified(&outside).len(),
        1,
        "the window has passed, so the condition is announced again"
    );
    assert_eq!(whole_inbox(&attention).remove(0).occurrences, U64::new(3));
}

// ----- Quiet hours -------------------------------------------------------------------------

/// A window that covers noon, which every reading in these tests falls inside.
fn quiet_over_noon() -> QuietHours {
    QuietHours {
        start_minute: U64::new(11 * 60),
        end_minute: U64::new(13 * 60),
        zone: Nullable::some("Africa/Johannesburg".to_owned()),
    }
}

#[test]
fn an_announcement_inside_quiet_hours_is_deferred_and_released_when_they_end() {
    let mut attention = engine();
    attention
        .set_quiet_hours(Some(quiet_over_noon()))
        .expect("the store records the window");
    let outcomes = attention
        .apply(&approval(1, 1_000, "req-1"), reading(0))
        .expect("the store records the decision");
    assert!(
        matches!(
            outcomes.as_slice(),
            [Outcome::Raised { .. }, Outcome::Deferred { .. }]
        ),
        "an announcement is held rather than sent: {outcomes:?}"
    );

    // The item is in the inbox throughout, at the level its rule asks for.
    let item = whole_inbox(&attention).remove(0);
    assert_eq!(item.level, AttentionLevel::Urgent);
    assert_eq!(item.notification, NotificationState::Deferred);

    // One hour later the window has ended and the held announcement is released.
    let after = HostReading::new(boot(), 3_600_000, NOON + 3_600_000, true);
    assert!(
        !attention
            .engine()
            .expect("the store is this owner's")
            .quiet_now(after)
    );
    let released = attention
        .tick_all(after)
        .expect("the store records the release");
    assert!(
        released
            .iter()
            .any(|outcome| matches!(outcome, Outcome::Released { .. })),
        "the held announcement is released rather than dropped: {released:?}"
    );
    assert_eq!(
        whole_inbox(&attention).remove(0).notification,
        NotificationState::Delivered
    );
}

#[test]
fn a_repeat_that_falls_inside_quiet_hours_is_deferred_once_rather_than_on_every_tick() {
    let mut attention = engine();
    attention
        .apply(&approval(1, 1_000, "req-1"), reading(0))
        .expect("the store records the decision");
    attention
        .set_quiet_hours(Some(quiet_over_noon()))
        .expect("the store records the window");

    let due = attention
        .tick_all(reading(REMINDER_INTERVAL_MS))
        .expect("the store records the decision");
    assert!(
        matches!(due.as_slice(), [Outcome::Deferred { .. }]),
        "the repeat is held: {due:?}"
    );
    // The deadline is the end of the window rather than an interval that has already run, so the
    // host waits for the release instead of waking on every tick.
    let deadline = attention
        .engine()
        .expect("the store is this owner's")
        .next_deadline(reading(REMINDER_INTERVAL_MS))
        .expect("a deferred item waits for the window to end");
    assert!(
        deadline > REMINDER_INTERVAL_MS,
        "the next wake is the release, not an expired repeat"
    );
    for step in 1..4 {
        let again = attention
            .tick_all(reading(REMINDER_INTERVAL_MS + step))
            .expect("the store records the decision");
        assert!(again.is_empty(), "nothing is re-decided: {again:?}");
    }
}

#[test]
fn an_item_that_escalated_and_was_released_is_announced_once() {
    let mut attention = engine();
    attention
        .set_quiet_hours(Some(quiet_over_noon()))
        .expect("the store records the window");
    attention
        .apply(&adapter_failed(1, 1_000), reading(0))
        .expect("the store records the decision");
    // Long enough for the ladder, and past the end of the window.
    let after = HostReading::new(boot(), 3_600_000, NOON + 3_600_000, true);
    let outcomes = attention
        .tick_all(after)
        .expect("the store records the decision");
    let announcements = outcomes
        .iter()
        .filter(|outcome| {
            matches!(
                outcome,
                Outcome::Notified { .. } | Outcome::Deferred { .. } | Outcome::Released { .. }
            )
        })
        .count();
    assert_eq!(
        announcements, 1,
        "one decision per item per tick: {outcomes:?}"
    );
    assert!(
        outcomes.iter().any(|outcome| matches!(
            outcome,
            Outcome::Released {
                level: AttentionLevel::Urgent,
                ..
            }
        )),
        "and it goes out at the level the item now stands at: {outcomes:?}"
    );
}

#[test]
fn clearing_quiet_hours_releases_what_they_were_holding() {
    let mut attention = engine();
    attention
        .set_quiet_hours(Some(quiet_over_noon()))
        .expect("the store records the window");
    attention
        .apply(&approval(1, 1_000, "req-1"), reading(0))
        .expect("the store records the decision");
    attention
        .set_quiet_hours(None)
        .expect("the store records the window");
    // Clearing the window announces nothing by itself: the release is a timer decision, and the
    // deadline the engine reports while anything is deferred is now.
    assert_eq!(
        attention
            .engine()
            .expect("the store is this owner's")
            .next_deadline(reading(1_000)),
        Some(1_000),
        "the host is told to come back at once"
    );
    let released = attention
        .tick_all(reading(1_000))
        .expect("the store records the decision");
    assert!(matches!(released.as_slice(), [Outcome::Released { .. }]));
}

#[test]
fn quiet_hours_are_not_enforced_on_a_clock_this_host_cannot_prove() {
    let mut attention = engine();
    attention
        .set_quiet_hours(Some(quiet_over_noon()))
        .expect("the store records the window");
    let unproven = HostReading::new(boot(), 0, NOON, false);
    assert!(
        !attention
            .engine()
            .expect("the store is this owner's")
            .quiet_now(unproven)
    );
    let outcomes = attention
        .apply(&approval(1, 1_000, "req-1"), unproven)
        .expect("the store records the decision");
    assert_eq!(
        notified(&outcomes).len(),
        1,
        "an unprovable clock delivers rather than withholds: {outcomes:?}"
    );
    let read = attention
        .read_as(&actor("local:501"), &page(), unproven, Content::Whole)
        .expect("the page is served");
    assert!(!read.quiet_hours_provable);
    assert!(!read.quiet_now);
    assert!(
        read.quiet_hours.is_present(),
        "the window is still configured"
    );
}

// ----- The idle reminder -------------------------------------------------------------------

#[test]
fn the_idle_reminder_counts_from_the_request_rather_than_from_the_last_output() {
    let mut attention = engine();
    attention
        .apply(
            &pending_question(1, 1_000, question(9), true, 1_000),
            reading(0),
        )
        .expect("the store records the decision");

    // Output keeps arriving, which is not what the interval counts.
    for (sequence, at) in [(2_u64, 60_000_u64), (3, 120_000), (4, 180_000)] {
        attention
            .apply(&command(sequence, 1_000 + at, "true", 0), reading(at))
            .expect("the store records the decision");
    }

    let early = attention
        .tick_all(reading(IDLE_REMINDER_MS - 1))
        .expect("the store records the decision");
    assert!(
        raised(&early).is_empty(),
        "the interval has not passed: {early:?}"
    );

    let due = attention
        .tick_all(reading(IDLE_REMINDER_MS))
        .expect("the store records the decision");
    assert!(raised(&due).contains(&AttentionRule::InputIdleReminder));
    let reminder = whole_inbox(&attention)
        .into_iter()
        .find(|item| item.rule == AttentionRule::InputIdleReminder)
        .expect("the reminder is in the inbox");
    assert_eq!(reminder.level, AttentionLevel::Urgent);
}

#[test]
fn a_request_already_pending_when_the_engine_sees_it_is_reminded_on_its_own_interval() {
    let mut attention = engine();
    // The request became pending four minutes before the host recorded the event.
    attention
        .apply(
            &pending_question(1, 240_000, question(9), true, 0),
            reading(240_000),
        )
        .expect("the store records the decision");
    let early = attention
        .tick_all(reading(IDLE_REMINDER_MS - 1))
        .expect("the store records the decision");
    assert!(raised(&early).is_empty());
    let due = attention
        .tick_all(reading(IDLE_REMINDER_MS))
        .expect("the store records the decision");
    assert!(
        raised(&due).contains(&AttentionRule::InputIdleReminder),
        "the five minutes count from the request, not from when the host saw it"
    );
}

#[test]
fn an_answered_request_is_never_reminded_about() {
    let mut attention = engine();
    attention
        .apply(
            &pending_question(1, 1_000, question(9), true, 1_000),
            reading(0),
        )
        .expect("the store records the decision");
    attention
        .apply(
            &event(
                AttentionSource::Questions,
                2,
                2_000,
                EventKind::QuestionResolved {
                    question_id: question(9),
                    session_id: session(1),
                    answered: true,
                },
            ),
            reading(1_000),
        )
        .expect("the store records the decision");
    let due = attention
        .tick_all(reading(IDLE_REMINDER_MS * 2))
        .expect("the store records the decision");
    assert!(raised(&due).is_empty(), "nothing is waiting: {due:?}");
    assert!(whole_inbox(&attention).is_empty());
}

#[test]
fn an_unverified_request_never_becomes_attention_work() {
    let mut attention = engine();
    let outcomes = attention
        .apply(
            &pending_question(1, 1_000, question(9), false, 1_000),
            reading(0),
        )
        .expect("the store records the decision");
    assert!(outcomes.is_empty());
    let due = attention
        .tick_all(reading(IDLE_REMINDER_MS * 2))
        .expect("the store records the decision");
    assert!(due.is_empty(), "an unverified claim is not reminded about");
}

// ----- Escalation --------------------------------------------------------------------------

#[test]
fn an_unattended_adapter_failure_climbs_to_urgent() {
    let mut attention = engine();
    attention
        .apply(&adapter_failed(1, 1_000), reading(0))
        .expect("the store records the decision");
    assert_eq!(
        whole_inbox(&attention).remove(0).level,
        AttentionLevel::Notable
    );

    let climbed = attention
        .tick_all(reading(ADAPTER_ESCALATION_MS))
        .expect("the store records the decision");
    assert!(
        climbed.iter().any(|outcome| matches!(
            outcome,
            Outcome::Escalated {
                from: AttentionLevel::Notable,
                to: AttentionLevel::Urgent,
                ..
            }
        )),
        "the failure climbed its ladder: {climbed:?}"
    );
}

#[test]
fn one_actor_s_acknowledgement_does_not_silence_the_host_s_reminder() {
    let mut attention = engine();
    attention
        .apply(&adapter_failed(1, 1_000), reading(0))
        .expect("the store records the decision");
    attention
        .acknowledge_keys(
            &actor("device:phone"),
            // One session's adapter failure is keyed on the adapter within that session.
            &[key(
                &attention,
                AttentionRule::AdapterFailed,
                &Subject::adapter(one(), &"git"),
            )],
            reading(1),
        )
        .expect("the store records the acknowledgement");
    let climbed = attention
        .tick_all(reading(ADAPTER_ESCALATION_MS))
        .expect("the store records the decision");
    assert!(
        climbed.iter().any(|outcome| matches!(
            outcome,
            Outcome::Escalated {
                to: AttentionLevel::Urgent,
                ..
            }
        )),
        "the condition still stands, so the ladder still climbs: {climbed:?}"
    );
    assert_eq!(
        attention
            .inbox_as(&actor("local:501"), false, Content::Whole)
            .expect("the store is this owner's")
            .len(),
        1,
        "and another actor still has it to look at"
    );
}

#[test]
fn an_unanswered_approval_is_announced_again_at_its_rule_s_interval() {
    let mut attention = engine();
    attention
        .apply(&approval(1, 1_000, "req-1"), reading(0))
        .expect("the store records the decision");
    let quiet = attention
        .tick_all(reading(REMINDER_INTERVAL_MS - 1))
        .expect("the store records the decision");
    assert!(notified(&quiet).is_empty());
    let due = attention
        .tick_all(reading(REMINDER_INTERVAL_MS))
        .expect("the store records the decision");
    assert_eq!(notified(&due).len(), 1, "the approval is still waiting");
}

#[test]
fn the_next_deadline_is_the_earliest_timer_the_host_has_to_wake_for() {
    let mut attention = engine();
    attention
        .apply(
            &pending_question(1, 1_000, question(9), true, 1_000),
            reading(0),
        )
        .expect("the store records the decision");
    assert_eq!(
        attention
            .engine()
            .expect("the store is this owner's")
            .next_deadline(reading(0)),
        Some(IDLE_REMINDER_MS),
        "the idle reminder is the only timer"
    );
}

// ----- Application notices -----------------------------------------------------------------

/// KR-REQ-06.05: text an application prints is never an approval request: a notice that reads
/// like one stays an untrusted notice and raises no pending approval.
///
/// KR-REQ-19.05: terminal content is untrusted data: text a session printed that asks for an
/// approval authorises nothing.
#[test]
fn an_application_notice_is_untrusted_and_is_never_a_pending_approval() {
    let mut attention = engine();
    let outcomes = attention
        .apply(
            &notice(1, 1_000, "approve the deployment? [y/n]", false),
            reading(0),
        )
        .expect("the store records the decision");
    assert_eq!(
        raised(&outcomes),
        BTreeSet::from([AttentionRule::ApplicationNotice])
    );
    let item = whole_inbox(&attention).remove(0);
    assert!(!item.trusted, "any process can print one");
    assert_eq!(item.level, AttentionLevel::Informational);
    assert_eq!(item.rule, AttentionRule::ApplicationNotice);
    assert!(
        !whole_inbox(&attention)
            .iter()
            .any(|item| item.rule == AttentionRule::PendingApproval),
        "nothing a notice says makes it an approval"
    );
}

/// KR-REQ-25.02: an application notice with no input-lease holder is routed by the owner's
/// notification policy, and Attention retains it.
#[test]
fn a_notice_with_no_lease_holder_goes_to_the_owner_policy_and_stays_in_attention() {
    let mut attention = engine();
    attention
        .apply(&notice(1, 1_000, "build finished", false), reading(0))
        .expect("the store records the decision");
    assert_eq!(
        whole_inbox(&attention).remove(0).routing,
        AttentionRouting::OwnerPolicy
    );

    let mut attention = engine();
    attention
        .apply(&notice(1, 1_000, "build finished", true), reading(0))
        .expect("the store records the decision");
    assert_eq!(
        whole_inbox(&attention).remove(0).routing,
        AttentionRouting::LeaseHolder,
        "a lease holder is the destination section 8 gives it"
    );
    assert_eq!(
        whole_inbox(&attention).len(),
        1,
        "it is retained in Attention either way"
    );
}

/// KR-REQ-25.02: an OSC notification stays an untrusted notice: no wait raises it above
/// informational, and no rule repeats it.
#[test]
fn an_untrusted_notice_never_reaches_an_urgent_level_however_long_it_waits() {
    let mut attention = engine();
    attention
        .apply(&notice(1, 1_000, "build finished", false), reading(0))
        .expect("the store records the decision");
    attention
        .tick_all(reading(IDLE_REMINDER_MS * 12))
        .expect("the store records the decision");
    let item = whole_inbox(&attention).remove(0);
    assert!(!item.trusted, "any process can print one");
    assert_eq!(item.level, AttentionLevel::Informational);
    assert_eq!(rule(AttentionRule::ApplicationNotice).repeat_ms, None);
}

// ----- Acknowledgement ---------------------------------------------------------------------

#[test]
fn an_acknowledgement_affects_only_the_actor_that_made_it() {
    let mut attention = engine();
    attention
        .apply(&approval(1, 1_000, "req-1"), reading(0))
        .expect("the store records the decision");
    let acknowledged = attention
        .acknowledge_keys(
            &actor("device:phone"),
            &[key(
                &attention,
                AttentionRule::PendingApproval,
                &approval_subject("req-1"),
            )],
            reading(1_000),
        )
        .expect("the store records the acknowledgement");
    assert_eq!(acknowledged.acknowledged.len(), 1);
    assert_eq!(acknowledged.revision, U64::new(1));
    assert!(
        attention
            .inbox_as(&actor("device:phone"), false, Content::Whole)
            .expect("the store is this owner's")
            .is_empty()
    );
    assert_eq!(
        attention
            .inbox_as(&actor("local:501"), false, Content::Whole)
            .expect("the store is this owner's")
            .len(),
        1,
        "another actor has not seen it"
    );
}

#[test]
fn a_later_occurrence_is_work_an_earlier_acknowledgement_does_not_cover() {
    let mut attention = engine();
    attention
        .apply(&approval(1, 1_000, "req-1"), reading(0))
        .expect("the store records the decision");
    attention
        .acknowledge_keys(
            &actor("device:phone"),
            &[key(
                &attention,
                AttentionRule::PendingApproval,
                &approval_subject("req-1"),
            )],
            reading(1_000),
        )
        .expect("the store records the acknowledgement");
    assert!(
        attention
            .inbox_as(&actor("device:phone"), false, Content::Whole)
            .expect("the store is this owner's")
            .is_empty()
    );
    attention
        .apply(&approval(2, 100_000, "req-1"), reading(90_000))
        .expect("the store records the decision");
    assert_eq!(
        attention
            .inbox_as(&actor("device:phone"), false, Content::Whole)
            .expect("the store is this owner's")
            .len(),
        1,
        "the condition happened again"
    );
}

#[test]
fn acknowledging_a_key_the_host_holds_no_item_for_records_nothing() {
    let mut attention = engine();
    let acknowledged = attention
        .acknowledge_keys(
            &actor("device:phone"),
            &[key(
                &attention,
                AttentionRule::PendingApproval,
                &approval_subject("never-raised"),
            )],
            reading(0),
        )
        .expect("the store records the acknowledgement");
    assert!(acknowledged.acknowledged.is_empty());
}

// ----- The inbox bound and its page ---------------------------------------------------------

fn page() -> AttentionReadParams {
    AttentionReadParams {
        session_id: Nullable::some(session(1)),
        include_acknowledged: true,
        max_items: U64::new(50),
        after: Nullable::null(),
    }
}

#[test]
fn the_inbox_stays_inside_its_bound_and_says_how_much_it_let_go_of() {
    let mut attention = engine();
    let bound = MAX_RETAINED_ATTENTION_ITEMS;
    for index in 0..bound + 10 {
        attention
            .apply(
                &notice(index + 1, 1_000 + index, &format!("notice {index}"), false),
                reading(index * 61_000),
            )
            .expect("the store records the decision");
        // A delivery consumer has recorded each decision, so what is left is a record of a
        // condition rather than work in flight, which is what the bound is a bound on.
        deliver(&mut attention);
    }
    let items = whole_inbox(&attention);
    assert_eq!(items.len(), usize::try_from(bound).expect("a small bound"));
    let read = attention
        .read_as(&actor("local:501"), &page(), reading(0), Content::Whole)
        .expect("the page is served");
    assert_eq!(read.dropped, U64::new(10), "and it says what it let go of");
    assert!(
        read.more,
        "a page of fifty is not the whole of five hundred"
    );
    assert_eq!(read.items.len(), 50);
}

#[test]
fn a_page_continues_after_the_key_it_was_given() {
    let mut attention = engine();
    for index in 0..5 {
        attention
            .apply(
                &notice(index + 1, 1_000 + index, &format!("notice {index}"), false),
                reading(index * 61_000),
            )
            .expect("the store records the decision");
    }
    let first = attention
        .read_as(
            &actor("local:501"),
            &AttentionReadParams {
                max_items: U64::new(2),
                ..page()
            },
            reading(0),
            Content::Whole,
        )
        .expect("the page is served");
    assert_eq!(first.items.len(), 2);
    assert!(first.more);
    let next = attention
        .read_as(
            &actor("local:501"),
            &AttentionReadParams {
                max_items: U64::new(2),
                after: Nullable::some(first.items[1].key.clone()),
                ..page()
            },
            reading(0),
            Content::Whole,
        )
        .expect("the page is served");
    assert_eq!(next.items.len(), 2);
    assert_ne!(next.items[0].key, first.items[0].key);
    assert_ne!(next.items[0].key, first.items[1].key);
}

#[test]
fn an_urgent_item_outlives_an_informational_one_when_the_bound_bites() {
    let mut attention = engine();
    attention
        .apply(&approval(1, 500, "req-1"), reading(0))
        .expect("the store records the decision");
    let bound = MAX_RETAINED_ATTENTION_ITEMS;
    for index in 0..bound {
        attention
            .apply(
                &notice(index + 1, 1_000 + index, &format!("notice {index}"), false),
                reading((index + 1) * 61_000),
            )
            .expect("the store records the decision");
    }
    assert!(
        whole_inbox(&attention)
            .iter()
            .any(|item| item.rule == AttentionRule::PendingApproval),
        "the oldest item is kept because it is the most urgent"
    );
}

#[test]
fn the_bound_never_forgets_a_condition_somebody_is_still_waiting_on() {
    let mut attention = engine();
    let bound = MAX_RETAINED_ATTENTION_ITEMS;
    for index in 0..bound + 20 {
        attention
            .apply(
                &approval(index + 1, 1_000 + index, &format!("req-{index}")),
                reading(index * 61_000),
            )
            .expect("the store records the decision");
    }
    let items = whole_inbox(&attention);
    assert_eq!(
        items.len(),
        usize::try_from(bound).expect("a small bound") + 20,
        "the inbox goes over its bound rather than forgetting an unanswered approval"
    );
    assert_eq!(
        attention
            .read_as(&actor("local:501"), &page(), reading(0), Content::Whole)
            .expect("the page is served")
            .dropped,
        U64::new(0),
        "and nothing was let go of"
    );
}

#[test]
fn a_caller_the_host_cannot_narrow_is_served_the_record_without_the_session_s_text() {
    let mut attention = engine();
    let failed = command(1, 1_000, "cargo test --workspace", 101);
    attention
        .apply(&failed, reading(0))
        .expect("the store records the decision");
    let turn = turn_completed(1, 2_000, 1);
    attention
        .apply(&turn, reading(61_000))
        .expect("the store records the decision");

    // The store keeps no session text at all. What it hands a caller that may be served the text
    // is the record each item's text is read from, and the text itself is read from that record's
    // owner when the page is served.
    let whole = attention
        .read(
            &actor("device:phone"),
            &Viewer::Owner,
            &page(),
            reading(61_000),
            Content::Whole,
        )
        .expect("the page is served");
    assert_eq!(
        whole.texts.len(),
        whole.result.items.len(),
        "every item names the record its text is read from"
    );
    for (index, record) in &whole.texts {
        assert_eq!(whole.result.items[*index].summary, Nullable::null());
        assert!(*record == failed.cursor || *record == turn.cursor);
    }
    let narrowed = attention
        .read(
            &actor("device:phone"),
            &Viewer::Owner,
            &page(),
            reading(61_000),
            Content::Narrowed,
        )
        .expect("the page is served");
    assert!(
        narrowed.texts.is_empty(),
        "a caller the host cannot narrow is pointed at no text"
    );
    assert_eq!(
        narrowed.result.items.len(),
        whole.result.items.len(),
        "the same items"
    );
    for item in &narrowed.result.items {
        assert_eq!(item.summary, Nullable::null(), "without the session's text");
        assert!(item.occurrences.get() >= 1, "with the host's own record");
    }

    let changed = attention
        .changed(
            &actor("device:phone"),
            &Viewer::Owner,
            session(1),
            100,
            0,
            Content::Narrowed,
        )
        .expect("the store is this owner's");
    assert!(!changed.result.changes.is_empty());
    assert!(changed.texts.is_empty());
    assert!(
        changed
            .result
            .changes
            .iter()
            .all(|change| change.summary == Nullable::null())
    );
    assert!(
        changed.result.summary.0.is_none(),
        "and not a paraphrase of it either"
    );
    let whole_changes = attention
        .changed(
            &actor("local:501"),
            &Viewer::Owner,
            session(1),
            100,
            0,
            Content::Whole,
        )
        .expect("the store is this owner's");
    assert_eq!(
        whole_changes.texts.len(),
        whole_changes.result.changes.len(),
        "a change's text is read from its record too"
    );
}

// ----- Review state ------------------------------------------------------------------------

fn turn_completed(sequence: u64, at_ms: u64, version: u64) -> SourceEvent {
    event(
        AttentionSource::Semantic,
        sequence,
        at_ms,
        EventKind::TurnCompleted {
            session_id: session(1),
            turn_id: AgentTurnId::new("turn-1").expect("an identifier"),
            version,
            change_set: Some((ChangeSetId::new(Uuid::from_bytes([5; 16])), version)),
            summary: "rewrote the parser".to_owned(),
        },
    )
}

fn turn_subject() -> ReviewSubject {
    ReviewSubject::CompletedTurn {
        session_id: session(1),
        turn_id: AgentTurnId::new("turn-1").expect("an identifier"),
    }
}

#[test]
fn a_review_acknowledgement_binds_the_version_it_was_made_against() {
    let mut attention = engine();
    attention
        .apply(&turn_completed(1, 1_000, 1), reading(0))
        .expect("the store records the decision");
    let answer = attention
        .review_as(&actor("local:501"), &turn_subject(), 1, reading(1_000))
        .expect("the version is one the host holds");
    assert_eq!(
        answer.review.acknowledged_version,
        Nullable::some(U64::new(1))
    );
    assert!(!answer.review.outstanding);
    assert_eq!(answer.revision, U64::new(1));

    attention
        .apply(&turn_completed(2, 2_000, 2), reading(2_000))
        .expect("the store records the decision");
    let states = review_states(&attention, "local:501", session(1));
    let turn = states
        .iter()
        .find(|state| matches!(state.subject, ReviewSubject::CompletedTurn { .. }))
        .expect("the turn is a subject");
    assert_eq!(turn.current_version, U64::new(2));
    assert_eq!(turn.acknowledged_version, Nullable::some(U64::new(1)));
    assert!(
        turn.outstanding,
        "a new change is new review work the old acknowledgement does not cover"
    );
}

#[test]
fn completing_a_review_takes_its_waiting_item_out_of_that_actor_s_inbox() {
    let mut attention = engine();
    attention
        .apply(&turn_completed(1, 1_000, 1), reading(0))
        .expect("the store records the decision");
    assert_eq!(
        attention
            .inbox_as(&actor("local:501"), false, Content::Whole)
            .expect("the store is this owner's")
            .len(),
        1
    );
    attention
        .review_as(&actor("local:501"), &turn_subject(), 1, reading(1_000))
        .expect("the version is one the host holds");
    assert!(
        attention
            .inbox_as(&actor("local:501"), false, Content::Whole)
            .expect("the store is this owner's")
            .is_empty(),
        "review state and the inbox say one thing"
    );
    assert_eq!(
        attention
            .inbox_as(&actor("device:phone"), false, Content::Whole)
            .expect("the store is this owner's")
            .len(),
        1,
        "and only for the actor that reviewed it"
    );

    attention
        .apply(&turn_completed(2, 200_000, 2), reading(120_000))
        .expect("the store records the decision");
    assert_eq!(
        attention
            .inbox_as(&actor("local:501"), false, Content::Whole)
            .expect("the store is this owner's")
            .len(),
        1,
        "a later version is work again"
    );
}

#[test]
fn a_review_acknowledgement_names_a_version_the_host_holds() {
    let mut attention = engine();
    assert!(
        attention
            .review_as(&actor("local:501"), &turn_subject(), 1, reading(0))
            .is_err(),
        "there is no such subject yet"
    );
    attention
        .apply(&turn_completed(1, 1_000, 1), reading(0))
        .expect("the store records the decision");
    assert!(
        attention
            .review_as(&actor("local:501"), &turn_subject(), 2, reading(0))
            .is_err(),
        "version two was never presented"
    );
    assert_eq!(
        attention
            .revision(&actor("local:501"))
            .expect("the store is this owner's"),
        0,
        "a refused acknowledgement records nothing"
    );
}

#[test]
fn a_review_acknowledgement_is_per_actor() {
    let mut attention = engine();
    attention
        .apply(&turn_completed(1, 1_000, 1), reading(0))
        .expect("the store records the decision");
    attention
        .review_as(&actor("local:501"), &turn_subject(), 1, reading(1_000))
        .expect("the version is one the host holds");
    let other = attention
        .reviews()
        .expect("the store is this owner's")
        .state(&actor("device:phone"), &turn_subject())
        .expect("the subject exists for every actor");
    assert!(other.outstanding, "another actor has not reviewed it");
    assert_eq!(other.acknowledged_version, Nullable::null());
}

#[test]
fn a_change_set_captured_outside_a_turn_is_review_work_of_its_own() {
    let mut attention = engine();
    attention
        .apply(
            &event(
                AttentionSource::Semantic,
                1,
                1_000,
                EventKind::ChangeSetCaptured {
                    session_id: session(1),
                    change_set_id: ChangeSetId::new(Uuid::from_bytes([7; 16])),
                    version: 4,
                    summary: "captured the workspace".to_owned(),
                },
            ),
            reading(0),
        )
        .expect("the store records the decision");
    let subject = ReviewSubject::ChangeSet {
        session_id: session(1),
        change_set_id: ChangeSetId::new(Uuid::from_bytes([7; 16])),
    };
    let state = attention
        .reviews()
        .expect("the store is this owner's")
        .state(&actor("local:501"), &subject)
        .expect("the change set is a subject");
    assert_eq!(state.current_version, U64::new(4));
    assert!(state.outstanding);
    attention
        .review_as(&actor("local:501"), &subject, 4, reading(1_000))
        .expect("the version is one the host holds");
}

#[test]
fn a_turn_s_change_set_carries_its_own_version() {
    let mut attention = engine();
    attention
        .apply(
            &event(
                AttentionSource::Semantic,
                1,
                1_000,
                EventKind::TurnCompleted {
                    session_id: session(1),
                    turn_id: AgentTurnId::new("turn-1").expect("an identifier"),
                    version: 2,
                    change_set: Some((ChangeSetId::new(Uuid::from_bytes([5; 16])), 9)),
                    summary: "rewrote the parser".to_owned(),
                },
            ),
            reading(0),
        )
        .expect("the store records the decision");
    let states = review_states(&attention, "local:501", session(1));
    let mut versions: Vec<_> = states
        .iter()
        .map(|state| state.current_version.get())
        .collect();
    versions.sort_unstable();
    assert_eq!(versions, vec![2, 9], "each subject is at its own version");
}

/// A device whose history reaches back to `history_from_ms`, over every session, whose grant
/// reaches the versions of a change set from the number `floor` gives, when it gives one, and
/// whose host found every version the device could send back to exist.
fn a_device<'a>(
    admits: &'a dyn Fn(SessionId) -> bool,
    history_from_ms: u64,
    floor: &'a dyn Fn(ChangeSetId) -> Option<u64>,
) -> Viewer<'a> {
    a_device_holding(admits, history_from_ms, floor, &|_, _| true)
}

/// A device as [`a_device`] builds it, for which the host read which exact versions of a change
/// set exist and lie inside its grant: `holds` says it for one version.
fn a_device_holding<'a>(
    admits: &'a dyn Fn(SessionId) -> bool,
    history_from_ms: u64,
    floor: &'a dyn Fn(ChangeSetId) -> Option<u64>,
    holds: &'a dyn Fn(ChangeSetId, u64) -> bool,
) -> Viewer<'a> {
    Viewer::Device(DeviceScope {
        grant_id: GrantId::new(Uuid::from_bytes([1; 16])),
        session_view: true,
        automation_manage: false,
        host_manage: false,
        items_readable: false,
        admits_session: admits,
        history_from_ms,
        change_set_floor: floor,
        change_set_holds: holds,
    })
}

/// Records one version of a change set, captured for one session.
fn change_set_captured(
    attention: &mut Attention,
    sequence: u64,
    at_ms: u64,
    session_byte: u8,
    change_set_id: ChangeSetId,
    version: u64,
) {
    attention
        .apply(
            &event(
                AttentionSource::Semantic,
                sequence,
                at_ms,
                EventKind::ChangeSetCaptured {
                    session_id: session(session_byte),
                    change_set_id,
                    version,
                    summary: "captured the workspace".to_owned(),
                },
            ),
            reading(0),
        )
        .expect("the store records the decision");
}

/// KR-REQ-10.49: a review subject of a change set whose current version lies below the first
/// version a device's history reaches is answered to that device as one the host never held, though
/// the moment the host recorded it lies inside the history. Two sessions each hold one subject of
/// one change set, session A at version 2 and session B at version 4, both recorded at 200 for a
/// device whose history starts at 150 and reaches the change set from version 4: the list holds B's
/// subject and not A's, an acknowledgement of A's is answered as of a subject never held, the
/// session's change log still shows the capture, and the owner is shown both. A change set whose
/// floor the host did not read is shown nothing of.
#[test]
fn a_review_subject_below_the_first_version_a_device_reaches_is_answered_as_one_never_held() {
    let mut attention = engine();
    let change_set_id = ChangeSetId::new(Uuid::from_bytes([7; 16]));
    change_set_captured(&mut attention, 1, 200, 1, change_set_id, 2);
    change_set_captured(&mut attention, 2, 200, 2, change_set_id, 4);
    let subject_of = |owner: u8| ReviewSubject::ChangeSet {
        session_id: session(owner),
        change_set_id,
    };
    let (a, b) = (subject_of(1), subject_of(2));
    let phone = actor("device:phone");
    let admits = |_: SessionId| true;
    let floor = |asked: ChangeSetId| (asked == change_set_id).then_some(4);
    let none = |_: ChangeSetId| None;
    let device = a_device(&admits, NOON + 150, &floor);

    let listed = |viewer: &Viewer<'_>| -> Vec<ReviewSubject> {
        attention
            .review_states(&phone, viewer, None, None, MAX_REVIEW_SUBJECTS)
            .expect("the page starts at the oldest")
            .0
            .into_iter()
            .map(|state| state.subject)
            .collect()
    };
    assert_eq!(listed(&device), vec![b.clone()]);
    assert_eq!(listed(&Viewer::Owner), vec![a.clone(), b.clone()]);
    assert_eq!(
        attention.review_state(&phone, &device, &a).expect("read"),
        None
    );
    assert!(
        attention
            .review_state(&phone, &device, &b)
            .expect("read")
            .is_some()
    );
    assert_eq!(
        listed(&a_device(&admits, NOON + 150, &none)),
        Vec::<ReviewSubject>::new(),
        "a change set whose floor was not read is shown nothing of"
    );

    let refused = attention
        .acknowledge_review(&phone, &device, &a, 2, reading(1_000))
        .expect_err("a subject below the floor is not one the device may acknowledge");
    assert!(
        matches!(refused, kr_attention::Error::UnknownReviewSubject { .. }),
        "{refused:?}"
    );
    let shown_four = 4 + attention
        .engine()
        .expect("the store is this owner's")
        .key_secret()
        .change_set_offset(change_set_id, NOON + 150);
    attention
        .acknowledge_review(&phone, &device, &b, shown_four, reading(1_000))
        .expect("a subject at the floor is");

    // The session's change log is the log's and shows the capture at 200 to a device that reaches
    // it by the date.
    let log = attention
        .changed(&phone, &device, session(1), 100, 0, Content::Narrowed)
        .expect("the change log is read");
    assert_eq!(log.result.changes.len(), 1, "{:?}", log.result.changes);
    assert_eq!(log.result.changes[0].at_ms.get(), NOON + 200);
}

/// KR-REQ-10.49: a device whose history has a bound reaches no version of a change set whose first
/// reached version the host did not read, and a subject of that change set is answered to it as one
/// the host never held: an acknowledgement is refused as of a subject never held, and not as of a
/// number never shown, which would tell the device that the subject exists, and a page cannot
/// continue after the subject. The owner and a device whose history reaches every moment reach
/// every version of it.
#[test]
fn a_change_set_whose_floor_the_host_did_not_read_is_answered_as_a_subject_never_held() {
    let mut attention = engine();
    let change_set_id = ChangeSetId::new(Uuid::from_bytes([7; 16]));
    change_set_captured(&mut attention, 1, 200, 1, change_set_id, 4);
    let subject = ReviewSubject::ChangeSet {
        session_id: session(1),
        change_set_id,
    };
    let phone = actor("device:phone");
    let admits = |_: SessionId| true;
    let none = |_: ChangeSetId| None;
    let bounded = a_device(&admits, NOON + 150, &none);

    assert!(!bounded.reaches_version(change_set_id, 4));
    assert!(!bounded.reaches_version(change_set_id, u64::MAX));
    assert!(Viewer::Owner.reaches_version(change_set_id, 4));
    assert!(a_device(&admits, 0, &none).reaches_version(change_set_id, 4));

    let refused = attention
        .acknowledge_review(&phone, &bounded, &subject, 4, reading(1_000))
        .expect_err("a subject whose floor was not read is not one the device may acknowledge");
    assert!(
        matches!(refused, kr_attention::Error::UnknownReviewSubject { .. }),
        "{refused:?}"
    );
    let continued = attention
        .review_states(&phone, &bounded, None, Some(&subject), MAX_REVIEW_SUBJECTS)
        .expect_err("a page cannot continue after a subject the device cannot be shown");
    assert!(
        matches!(continued, kr_attention::Error::UnknownContinuation { .. }),
        "{continued:?}"
    );
    assert_eq!(
        attention
            .review_state(&phone, &bounded, &subject)
            .expect("read"),
        None
    );
    assert!(
        attention
            .review_state(&phone, &Viewer::Owner, &subject)
            .expect("read")
            .is_some(),
        "the owner is shown the subject"
    );
}

/// KR-REQ-10.49: the host's own words for a captured version of a change set name the version's
/// number and its change set, so a reader whose history does not reach every moment is told a
/// sentence that names neither, while the owner and a device whose history reaches every moment
/// read the words the host recorded. The words of any other change are told as recorded to all
/// three.
#[test]
fn the_words_for_a_captured_version_name_no_number_to_a_device_whose_history_has_a_bound() {
    let mut attention = engine();
    let change_set_id = ChangeSetId::new(Uuid::from_bytes([7; 16]));
    let host_words = format!("version 424242 of change set {change_set_id} was recorded");
    // The host's own observation of a change set, not a record a session wrote, so the words
    // are the host's.
    let heard = |sequence: u64, at_ms: u64, kind: EventKind| {
        SourceEvent::new(
            EventCursor::new(AttentionSource::Semantic, sequence),
            TimestampMs::new(NOON + at_ms),
            kind,
        )
    };
    for event in [
        heard(
            1,
            200,
            EventKind::ChangeSetCaptured {
                session_id: session(1),
                change_set_id,
                version: 424_242,
                summary: host_words.clone(),
            },
        ),
        heard(
            2,
            210,
            EventKind::CommandCompleted {
                session_id: session(1),
                command: "cargo test".to_owned(),
                exit_code: 101,
            },
        ),
    ] {
        attention
            .apply(&event, reading(0))
            .expect("the store records the decision");
    }
    let phone = actor("device:phone");
    let admits = |_: SessionId| true;
    let none = |_: ChangeSetId| None;
    let summaries = |viewer: &Viewer<'_>| -> Vec<Option<String>> {
        attention
            .changed(&phone, viewer, session(1), 100, 0, Content::Narrowed)
            .expect("the change log is read")
            .result
            .changes
            .into_iter()
            .map(|change| change.summary.0)
            .collect()
    };
    let command = Some("cargo test exited 101".to_owned());
    let as_recorded = vec![Some(host_words.clone()), command.clone()];

    assert_eq!(summaries(&Viewer::Owner), as_recorded, "the owner");
    assert_eq!(
        summaries(&a_device(&admits, 0, &none)),
        as_recorded,
        "a device whose history starts at the beginning of time"
    );
    let told = summaries(&a_device(&admits, NOON + 150, &none));
    assert_eq!(
        told,
        vec![
            Some("a version of a change set was recorded".to_owned()),
            command
        ],
        "a device whose history starts at a moment"
    );
    let shown = format!("{told:?}");
    assert!(!shown.contains("424242"), "{shown}");
    assert!(!shown.contains(&change_set_id.to_string()), "{shown}");
}

/// KR-REQ-10.49: an acknowledgement of a version below the first one a device's history reaches is
/// not shown to it, and the review work stays outstanding.
#[test]
fn an_acknowledgement_of_a_version_below_the_first_a_device_reaches_is_not_shown() {
    let mut attention = engine();
    let change_set_id = ChangeSetId::new(Uuid::from_bytes([7; 16]));
    let subject = ReviewSubject::ChangeSet {
        session_id: session(2),
        change_set_id,
    };
    let phone = actor("device:phone");
    change_set_captured(&mut attention, 1, 200, 2, change_set_id, 3);
    attention
        .review_as(&phone, &subject, 3, reading(1_000))
        .expect("the owner's own reading of the version it holds");
    change_set_captured(&mut attention, 2, 300, 2, change_set_id, 4);

    let admits = |_: SessionId| true;
    let reaches_from_four = |asked: ChangeSetId| (asked == change_set_id).then_some(4);
    let reaches_from_three = |asked: ChangeSetId| (asked == change_set_id).then_some(3);
    let state_for = |floor: &dyn Fn(ChangeSetId) -> Option<u64>| {
        attention
            .review_state(&phone, &a_device(&admits, NOON + 150, floor), &subject)
            .expect("read")
            .expect("the subject is one the device reaches")
    };
    let offset = attention
        .engine()
        .expect("the store is this owner's")
        .key_secret()
        .change_set_offset(change_set_id, NOON + 150);
    let shown = state_for(&reaches_from_four);
    assert_eq!(shown.current_version, U64::new(4 + offset));
    assert_eq!(shown.acknowledged_version, Nullable::null());
    assert_eq!(shown.acknowledged_at_ms, Nullable::null());
    assert!(shown.outstanding, "the version it holds was never read");

    let reached = state_for(&reaches_from_three);
    assert_eq!(
        reached.acknowledged_version,
        Nullable::some(U64::new(3 + offset))
    );
    assert!(reached.outstanding);
}

/// What `review_as` refuses a number with: the number sent and the current one, as the caller is
/// shown it.
fn unknown_review_version(refused: kr_attention::Error) -> (u64, u64) {
    match refused {
        kr_attention::Error::UnknownReviewVersion {
            version, current, ..
        } => (version, current),
        other => panic!("the number is one the host never showed, not: {other:?}"),
    }
}

/// KR-REQ-10.49: a device whose history starts at a moment is shown the version a review subject
/// of a change set is at as the host's number plus an offset that the change set, the moment and
/// the host's secret fix, and it can send back only a number it was shown. The host's own number,
/// the offset, every number below the first version the history reaches and every number past the
/// current one are refused in the device's numbers, whatever they are, and store nothing. A number
/// that was shown takes, and is shown again as it was.
#[test]
fn a_device_is_shown_a_review_version_of_a_change_set_as_the_hosts_number_plus_an_offset() {
    let mut attention = engine();
    let change_set_id = ChangeSetId::new(Uuid::from_bytes([7; 16]));
    let subject = ReviewSubject::ChangeSet {
        session_id: session(2),
        change_set_id,
    };
    let phone = actor("device:phone");
    change_set_captured(&mut attention, 1, 200, 2, change_set_id, 3);
    change_set_captured(&mut attention, 2, 300, 2, change_set_id, 5);
    let bound = NOON + 150;
    let offset = attention
        .engine()
        .expect("the store is this owner's")
        .key_secret()
        .change_set_offset(change_set_id, bound);
    let admits = |_: SessionId| true;
    let reaches_from_three = |asked: ChangeSetId| (asked == change_set_id).then_some(3);
    let device = a_device(&admits, bound, &reaches_from_three);

    let shown = attention
        .review_state(&phone, &device, &subject)
        .expect("read")
        .expect("the subject is one the device reaches");
    assert_eq!(shown.current_version, U64::new(5 + offset));
    assert!(shown.current_version.get() >= kr_protocol::numbering::OFFSET_FLOOR);

    let held = |attention: &Attention| {
        attention
            .reviews()
            .expect("the store is this owner's")
            .all_acknowledgements()
            .clone()
    };
    let before = held(&attention);
    for sent in [5, 3, 0, offset, offset + 2, offset + 6, u64::MAX] {
        let refused = attention
            .acknowledge_review(&phone, &device, &subject, sent, reading(1_000))
            .expect_err("a number the host did not show this device is refused");
        assert_eq!(
            unknown_review_version(refused),
            (sent, 5 + offset),
            "the refusal states the number sent and the one shown, and no number of the host's"
        );
    }
    assert_eq!(held(&attention), before, "a refused number stores nothing");

    attention
        .acknowledge_review(&phone, &device, &subject, 3 + offset, reading(1_000))
        .expect("the first version the device was shown");
    let recorded = attention
        .reviews()
        .expect("the store is this owner's")
        .state(&phone, &subject)
        .expect("the subject is held");
    assert_eq!(
        recorded.acknowledged_version,
        Nullable::some(U64::new(3)),
        "the store keeps the host's own number"
    );
    let shown = attention
        .review_state(&phone, &device, &subject)
        .expect("read")
        .expect("the subject is one the device reaches");
    assert_eq!(
        shown.acknowledged_version,
        Nullable::some(U64::new(3 + offset)),
        "and the device is shown the number it sent"
    );
    assert!(shown.outstanding, "the current version is not read yet");
    attention
        .acknowledge_review(&phone, &device, &subject, 5 + offset, reading(2_000))
        .expect("the current version the device was shown");
    let shown = attention
        .review_state(&phone, &device, &subject)
        .expect("read")
        .expect("the subject is one the device reaches");
    assert!(!shown.outstanding);
}

/// KR-REQ-10.49: a number inside a gap of the versions a device was shown is taken only for a
/// version that the host found to exist inside the device's grant. A device that was shown versions
/// 3 and 5 of a change set, from the floor 3, holds a range of numbers that also covers version 4:
/// the number of 4 is refused in the device's numbers, the one shown for the current version, when
/// 4 never was or was recorded for a session the grant does not admit, and it takes when 4 exists
/// inside the grant. A refused number stores nothing.
#[test]
fn a_number_inside_a_gap_of_the_versions_shown_is_taken_only_for_a_version_the_grant_reaches() {
    let mut attention = engine();
    let change_set_id = ChangeSetId::new(Uuid::from_bytes([7; 16]));
    let subject = ReviewSubject::ChangeSet {
        session_id: session(2),
        change_set_id,
    };
    let phone = actor("device:phone");
    change_set_captured(&mut attention, 1, 200, 2, change_set_id, 3);
    change_set_captured(&mut attention, 2, 300, 2, change_set_id, 5);
    let bound = NOON + 150;
    let offset = attention
        .engine()
        .expect("the store is this owner's")
        .key_secret()
        .change_set_offset(change_set_id, bound);
    let admits = |_: SessionId| true;
    let floor = |asked: ChangeSetId| (asked == change_set_id).then_some(3);
    let shown_only =
        |asked: ChangeSetId, version: u64| asked == change_set_id && (version == 3 || version == 5);
    let all_four =
        |asked: ChangeSetId, version: u64| asked == change_set_id && (3..=5).contains(&version);
    let held = |attention: &Attention| {
        attention
            .reviews()
            .expect("the store is this owner's")
            .all_acknowledgements()
            .clone()
    };

    let device = a_device_holding(&admits, bound, &floor, &shown_only);
    let before = held(&attention);
    let refused = attention
        .acknowledge_review(&phone, &device, &subject, 4 + offset, reading(1_000))
        .expect_err("version 4 is not one the grant reaches, and its number is in the range shown");
    assert_eq!(
        unknown_review_version(refused),
        (4 + offset, 5 + offset),
        "the refusal is the one of a number that was never shown"
    );
    assert_eq!(held(&attention), before, "a refused number stores nothing");
    attention
        .acknowledge_review(&phone, &device, &subject, 3 + offset, reading(1_000))
        .expect("version 3, which the grant reaches, takes");

    let reaching_four = a_device_holding(&admits, bound, &floor, &all_four);
    attention
        .acknowledge_review(&phone, &reaching_four, &subject, 4 + offset, reading(2_000))
        .expect("version 4 takes where it exists inside the grant");
    let recorded = attention
        .reviews()
        .expect("the store is this owner's")
        .state(&phone, &subject)
        .expect("the subject is held");
    assert_eq!(recorded.acknowledged_version, Nullable::some(U64::new(4)));
}

/// A turn that completes, with the version the record gives it.
fn turn_ended(sequence: u64, at_ms: u64, version: u64) -> SourceEvent {
    event(
        AttentionSource::Semantic,
        sequence,
        at_ms,
        EventKind::TurnCompleted {
            session_id: session(1),
            turn_id: AgentTurnId::new("turn-1").expect("an identifier"),
            version,
            change_set: None,
            summary: "rewrote the parser".to_owned(),
        },
    )
}

/// KR-REQ-10.49: a completed turn's version is a record's sequence, which every other record
/// shares, so a device whose history starts at a moment is shown a number for it that carries no
/// distance and can be compared for equality and for nothing else. A turn that ends twice, with
/// records between that the device is not shown, shows two such numbers; only the current one and
/// the one the device last acknowledged take, and an older number is refused in the device's
/// numbers whether it is lower than the current one or higher.
#[test]
fn a_turn_that_ends_twice_shows_two_numbers_that_carry_no_distance_and_only_two_take() {
    let mut attention = engine();
    let subject = turn_subject();
    let key = kr_attention::review::subject_key(&subject);
    let phone = actor("device:phone");
    let bound = NOON + 150;
    let admits = |_: SessionId| true;
    let none = |_: ChangeSetId| None;
    let device = a_device(&admits, bound, &none);
    let token = |attention: &Attention, version: u64| {
        attention
            .engine()
            .expect("the store is this owner's")
            .key_secret()
            .turn_token(&key, version, bound)
    };
    let shown_current = |attention: &Attention| {
        attention
            .review_state(&phone, &device, &subject)
            .expect("read")
            .expect("the subject is one the device reaches")
            .current_version
            .get()
    };

    // The versions the turn ends at are chosen from the host's own secret, which every store
    // draws for itself: the first is the one whose number is the lowest of a hundred, and the
    // second the first later one whose number is higher. Whatever the secret is, the first number
    // is then lower than the second, so that an ordered compare would take it once the turn has
    // ended again.
    let first = (1..=100_u64)
        .min_by_key(|version| token(&attention, *version))
        .expect("a hundred versions");
    let second = (first + 1..first + 1_000)
        .find(|version| token(&attention, *version) > token(&attention, first))
        .expect("a version whose number is higher than the lowest of a hundred");
    let third = second + 9;

    attention
        .apply(&turn_ended(1, 200, first), reading(0))
        .expect("the store records the decision");
    assert_eq!(shown_current(&attention), token(&attention, first));
    assert_ne!(shown_current(&attention), first);
    attention
        .apply(&turn_ended(2, 300, second), reading(0))
        .expect("the store records the decision");
    let current = token(&attention, second);
    assert_eq!(shown_current(&attention), current);

    let older: Vec<u64> = (1..second)
        .map(|version| token(&attention, version))
        .collect();
    assert!(
        token(&attention, first) < current && older.contains(&token(&attention, first)),
        "the stale numbers include one that an ordered compare would take"
    );
    for stale in older.into_iter().chain([first, second, current + 1]) {
        let refused = attention
            .acknowledge_review(&phone, &device, &subject, stale, reading(1_000))
            .expect_err("a number that is not the current one is refused");
        assert_eq!(unknown_review_version(refused), (stale, current));
    }
    assert!(
        attention
            .reviews()
            .expect("the store is this owner's")
            .state(&phone, &subject)
            .expect("the subject is held")
            .acknowledged_version
            == Nullable::null(),
        "a refused number stores nothing"
    );

    attention
        .acknowledge_review(&phone, &device, &subject, current, reading(1_000))
        .expect("the current number");
    attention
        .apply(&turn_ended(3, 400, third), reading(0))
        .expect("the store records the decision");
    let acknowledged = token(&attention, second);
    let newest = token(&attention, third);
    assert_eq!(shown_current(&attention), newest);
    attention
        .acknowledge_review(&phone, &device, &subject, acknowledged, reading(2_000))
        .expect("the number the device last acknowledged takes again");
    let state = attention
        .review_state(&phone, &device, &subject)
        .expect("read")
        .expect("the subject is one the device reaches");
    assert_eq!(
        state.acknowledged_version,
        Nullable::some(U64::new(acknowledged))
    );
    assert!(state.outstanding, "the newest version is still unread");
    let before_two_back = token(&attention, first);
    let refused = attention
        .acknowledge_review(&phone, &device, &subject, before_two_back, reading(3_000))
        .expect_err("the first number is neither the current one nor the acknowledged one");
    assert_eq!(unknown_review_version(refused), (before_two_back, newest));
    attention
        .acknowledge_review(&phone, &device, &subject, newest, reading(3_000))
        .expect("the newest number");
    assert!(
        !attention
            .review_state(&phone, &device, &subject)
            .expect("read")
            .expect("the subject is one the device reaches")
            .outstanding
    );
}

// ----- Changed since the last visit --------------------------------------------------------

/// KR-REQ-10.49: the changed-since-last-visit view of a viewer whose history starts after some of
/// the changes does not hold them. The owner is shown all of them, and the view of the viewer ends
/// after the last change, as the owner's does, so a viewer that acknowledges what it was shown has
/// seen up to the same place.
#[test]
fn a_viewer_is_shown_the_changes_its_history_reaches_and_no_earlier_ones() {
    let mut attention = engine();
    for (sequence, version) in [(1_u64, 1_u64), (2, 2), (3, 3)] {
        attention
            .apply(
                &turn_completed(sequence, 1_000 * sequence, version),
                reading(0),
            )
            .expect("the store records the decision");
    }
    let admits_one = |candidate: SessionId| candidate == session(1);
    let device = |history_from_ms: u64| {
        Viewer::Device(DeviceScope {
            grant_id: kr_protocol::ids::GrantId::new(Uuid::from_bytes([1; 16])),
            session_view: true,
            automation_manage: false,
            host_manage: false,
            items_readable: false,
            admits_session: &admits_one,
            history_from_ms,
            change_set_floor: &|_| None,
            change_set_holds: &|_, _| false,
        })
    };
    let phone = actor("device:phone");
    let all = attention
        .changed_as(&phone, 100, 0, Content::Narrowed)
        .expect("the store is this owner's");
    assert_eq!(
        all.changes.len(),
        6,
        "a turn and its change set, three times"
    );

    let later = attention
        .changed(
            &phone,
            &device(NOON + 2_000),
            session(1),
            100,
            0,
            Content::Narrowed,
        )
        .expect("the store is this owner's");
    assert_eq!(later.result.changes.len(), 4);
    assert!(
        later
            .result
            .changes
            .iter()
            .all(|change| change.at_ms.get() >= NOON + 2_000),
        "{:?}",
        later.result.changes
    );
    assert_eq!(
        later.result.from_cursor, later.result.changes[0].cursor,
        "the view starts at the first change the viewer is shown"
    );
    assert_eq!(
        later.result.to_cursor.get(),
        later.result.changes[3].cursor.get() + 1,
        "and ends after the last, which is the end of the whole log"
    );
    assert_eq!(all.to_cursor, 6);

    // A page holds the changes the viewer reaches, so earlier ones take none of its places.
    let page = attention
        .changed(
            &phone,
            &device(NOON + 2_000),
            session(1),
            2,
            0,
            Content::Narrowed,
        )
        .expect("the store is this owner's");
    assert_eq!(page.result.changes.len(), 2);
    assert!(page.result.more, "two more are reached past this page");

    let none = attention
        .changed(
            &phone,
            &device(u64::MAX),
            session(1),
            100,
            0,
            Content::Narrowed,
        )
        .expect("the store is this owner's");
    assert!(
        none.result.changes.is_empty(),
        "a history that reaches nothing"
    );
}

/// KR-REQ-10.49: a change recorded last that the viewer's history does not reach, because the
/// moment it carries is earlier than the viewer's bound, is not something more to ask for: the view
/// goes past it and says nothing more is to come, and the next view is not empty with `more` set.
#[test]
fn a_change_the_viewer_does_not_reach_at_the_end_of_the_log_leaves_nothing_more_to_ask_for() {
    let mut attention = engine();
    for (sequence, version, at_ms) in [
        (1_u64, 1_u64, 1_000_u64),
        (2, 2, 2_000),
        (3, 3, 3_000),
        (4, 4, 500),
    ] {
        attention
            .apply(&turn_completed(sequence, at_ms, version), reading(0))
            .expect("the store records the decision");
    }
    let admits_one = |candidate: SessionId| candidate == session(1);
    let viewer = Viewer::Device(DeviceScope {
        grant_id: kr_protocol::ids::GrantId::new(Uuid::from_bytes([1; 16])),
        session_view: true,
        automation_manage: false,
        host_manage: false,
        items_readable: false,
        admits_session: &admits_one,
        history_from_ms: NOON + 2_000,
        change_set_floor: &|_| None,
        change_set_holds: &|_, _| false,
    });
    let page = attention
        .changed(
            &actor("device:phone"),
            &viewer,
            session(1),
            100,
            0,
            Content::Narrowed,
        )
        .expect("the store is this owner's");
    assert_eq!(page.result.changes.len(), 4, "the second and third turns");
    assert!(
        !page.result.more,
        "the change recorded last is before the viewer's bound and is not more to come"
    );
    let all = attention
        .changed_as(&actor("device:phone"), 100, 0, Content::Narrowed)
        .expect("the store is this owner's");
    assert_eq!(
        page.result.to_cursor.get(),
        page.result.changes[3].cursor.get() + 1,
        "and the view ends after the last change it was shown"
    );
    assert_eq!(
        page.result.to_cursor.get() - page.result.from_cursor.get(),
        4,
        "not where the whole log does, which counts a change it may not be told of"
    );
    assert_eq!(all.to_cursor, 8);
}

/// A device that sees session 1, whose history reaches back to `history_from_ms`.
fn device_from(admits: &dyn Fn(SessionId) -> bool, history_from_ms: u64) -> Viewer<'_> {
    Viewer::Device(DeviceScope {
        grant_id: kr_protocol::ids::GrantId::new(Uuid::from_bytes([1; 16])),
        session_view: true,
        automation_manage: false,
        host_manage: false,
        items_readable: false,
        admits_session: admits,
        history_from_ms,
        change_set_floor: &|_| None,
        change_set_holds: &|_, _| false,
    })
}

/// KR-REQ-10.49: the first change a viewer with a history bound is shown does not say how many
/// came before its history. The cursors it is shown are the log's own plus an offset it cannot
/// know, so they count nothing, and they keep their order and their distances. The same bound is
/// numbered the same way every time, another bound another way, and the owner is shown the log's
/// own.
#[test]
fn a_bounded_viewer_is_not_shown_how_many_changes_came_before_its_history() {
    let mut attention = engine();
    for sequence in 1_u64..=4 {
        attention
            .apply(
                &turn_completed(sequence, 1_000 * sequence, sequence),
                reading(0),
            )
            .expect("the store records the decision");
    }
    let admits_one = |candidate: SessionId| candidate == session(1);
    let phone = actor("device:phone");
    let seen_from = |attention: &Attention, history_from_ms: u64| {
        attention
            .changed(
                &phone,
                &device_from(&admits_one, history_from_ms),
                session(1),
                100,
                0,
                Content::Narrowed,
            )
            .expect("the store is this owner's")
            .result
    };

    let owner = attention
        .changed_as(&phone, 100, 0, Content::Narrowed)
        .expect("the store is this owner's");
    assert_eq!(
        owner
            .changes
            .iter()
            .map(|change| change.cursor.get())
            .collect::<Vec<_>>(),
        (0..8).collect::<Vec<_>>(),
        "the owner is shown the log's own cursors"
    );

    // Reaches the last two turns: four changes, at the log's cursors 4 to 7.
    let later = seen_from(&attention, NOON + 3_000);
    let shown: Vec<u64> = later
        .changes
        .iter()
        .map(|change| change.cursor.get())
        .collect();
    assert_eq!(shown.len(), 4);
    assert!(
        shown.iter().all(|cursor| *cursor >= 1 << 60),
        "a cursor that is the log's own says how many changes came before it: {shown:?}"
    );
    assert_eq!(
        shown
            .windows(2)
            .map(|pair| pair[1] - pair[0])
            .collect::<Vec<_>>(),
        vec![1, 1, 1],
        "the order and the distances of the changes are kept"
    );
    assert_eq!(
        later.from_cursor.get(),
        shown[0],
        "the view starts at its first change"
    );
    assert_eq!(
        later.to_cursor.get(),
        shown[3] + 1,
        "and ends after its last"
    );

    // The same bound is numbered the same way when it is asked again, and another bound is not.
    assert_eq!(seen_from(&attention, NOON + 3_000).changes, later.changes);
    let earlier = seen_from(&attention, NOON + 2_000);
    assert_eq!(earlier.changes.len(), 6, "the last three turns");
    assert_ne!(
        earlier.changes[2].cursor, later.changes[0].cursor,
        "the same change is numbered another way for another bound"
    );

    // A history that reaches nothing is not told where the log ends either.
    let none = seen_from(&attention, u64::MAX);
    assert!(none.changes.is_empty());
    assert!(
        none.from_cursor.get() >= 1 << 60 && none.to_cursor == none.from_cursor,
        "{none:?}"
    );
}

/// KR-REQ-10.49: the number a viewer is shown for one fixed store secret, one session and one bound
/// is this, in every release: a device keeps the numbers it was shown, so a change of what the host
/// passes the derivation (the subject's kind, the session's text or the bound) moves every cursor
/// it holds. The literal is computed apart from this crate, as the HMAC-SHA256 chain the key and
/// the offset define, for the bytes 0 to 31 as the secret.
#[test]
fn the_visit_cursor_shown_for_one_fixed_secret_session_and_bound_never_changes() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    {
        let mut attention =
            Attention::open(&path, reading(0), &opener()).expect("the feature store opens");
        for sequence in 1_u64..=3 {
            attention
                .apply(
                    &turn_completed(sequence, 1_000 * sequence, sequence),
                    reading(0),
                )
                .expect("the store records the decision");
        }
    }
    {
        let connection = rusqlite::Connection::open(&path).expect("the store is a database");
        let fixed: Vec<u8> = (0..32).collect();
        connection
            .execute(
                "UPDATE attention_key_secret SET secret = ?1 WHERE id = 0",
                [fixed],
            )
            .expect("the secret is replaced");
    }
    let attention =
        Attention::open(&path, reading(1_000), &opener()).expect("the feature store opens");
    let admits_one = |candidate: SessionId| candidate == session(1);
    let viewer = device_from(&admits_one, NOON + 2_000);
    let numbering = attention
        .numbering(&actor("device:phone"), &viewer, session(1))
        .expect("the store is this owner's")
        .expect("a viewer with a bound is numbered");
    assert_eq!(numbering.shown(2), 2_223_806_543_411_512_230);
}

/// KR-REQ-10.49: a viewer with a bound sends back the number it was shown and the store takes the
/// log's own cursor for it. A number that is not one it was given is none: the log's own cursor,
/// one below the first number shown, and one past where the log ends. The owner, and a viewer whose history
/// reaches every moment, are not numbered.
#[test]
fn a_number_a_viewer_is_shown_is_the_one_it_sends_back() {
    let mut attention = engine();
    for sequence in 1_u64..=3 {
        attention
            .apply(
                &turn_completed(sequence, 1_000 * sequence, sequence),
                reading(0),
            )
            .expect("the store records the decision");
    }
    let admits_one = |candidate: SessionId| candidate == session(1);
    let phone = actor("device:phone");
    let viewer = device_from(&admits_one, NOON + 2_000);
    let numbering = attention
        .numbering(&phone, &viewer, session(1))
        .expect("the store is this owner's")
        .expect("a viewer with a bound is numbered");
    // Reaches the last two turns: the log's cursors 2 to 5, and the log ends at 6.
    for cursor in 2..=6 {
        assert_eq!(numbering.cursor(numbering.shown(cursor)), Some(cursor));
    }
    assert_eq!(
        numbering.shown(0),
        numbering.shown(2),
        "no number is shown for a place before the viewer's history"
    );
    assert_eq!(numbering.cursor(4), None, "the log's own cursor");
    assert_eq!(
        numbering.cursor(numbering.shown(2) - 1),
        None,
        "one below the first number shown: where the answer changes must not be where the offset is"
    );
    assert_eq!(
        numbering.cursor(numbering.shown(6) + 1),
        None,
        "past the end"
    );
    assert_eq!(numbering.cursor(numbering.shown(2) - 1_000_000_000), None);

    // A turn recorded later but dated before the viewer's history is not the viewer's, and the
    // numbers it takes in the log are not ones the viewer can be told of: the furthest number
    // taken stays where the last change the viewer reaches ends, and not where the log ends, or a
    // number refused would say how many changes were recorded beyond.
    attention
        .apply(&turn_completed(4, 500, 4), reading(0))
        .expect("the store records the decision");
    let numbering = attention
        .numbering(&phone, &viewer, session(1))
        .expect("the store is this owner's")
        .expect("a viewer with a bound is numbered");
    assert_eq!(
        numbering.cursor(numbering.shown(6)),
        Some(6),
        "the end of what the viewer was shown is still taken"
    );
    assert_eq!(
        numbering.cursor(numbering.shown(7)),
        None,
        "and the places the later turn took are not, though the log reaches them"
    );

    assert!(
        attention
            .numbering(&phone, &Viewer::Owner, session(1))
            .expect("the store is this owner's")
            .is_none(),
        "the owner is shown the log's own"
    );
    assert!(
        attention
            .numbering(&phone, &device_from(&admits_one, 0), session(1))
            .expect("the store is this owner's")
            .is_none(),
        "so is a viewer whose history reaches every moment"
    );
}

/// KR-REQ-10.49: where a viewer's own visit stands is part of how far it can have been shown. A
/// visit stored under a grant that reached further (the same device under a grant that was
/// replaced) lies past the last change the new bound reaches, and the number the viewer is shown
/// for that place is one it can send back.
#[test]
fn the_number_shown_for_a_visit_stored_under_a_wider_grant_is_taken_back() {
    let mut attention = engine();
    // The last turn is recorded last and dated before the later grant's bound.
    for (sequence, at_ms) in [(1_u64, 1_000_u64), (2, 3_000), (3, 4_000), (4, 500)] {
        attention
            .apply(&turn_completed(sequence, at_ms, sequence), reading(0))
            .expect("the store records the decision");
    }
    let admits_one = |candidate: SessionId| candidate == session(1);
    let phone = actor("device:phone");
    let stored = attention
        .acknowledge_visit(
            &phone,
            &device_from(&admits_one, 0),
            session(1),
            u64::MAX,
            Vec::new(),
        )
        .expect("the store records the visit");
    assert_eq!(stored.acknowledged_cursor.get(), 8, "the end of the log");

    // The later grant reaches the middle two turns: the log's cursors 2 to 5, and its visit stands
    // past them, at 8.
    let later = device_from(&admits_one, NOON + 2_000);
    let shown = attention
        .changed(&phone, &later, session(1), 100, 0, Content::Narrowed)
        .expect("the store is this owner's")
        .result
        .from_cursor
        .get();
    let numbering = attention
        .numbering(&phone, &later, session(1))
        .expect("the store is this owner's")
        .expect("a viewer with a bound is numbered");
    assert_eq!(
        numbering.cursor(shown),
        Some(8),
        "the number it was shown for its own visit is taken back"
    );
}

/// KR-REQ-10.49: when retention lets go of the changes a viewer's history started at, its first
/// number moves up with the first change it can still be shown, and a number it was shown before
/// is not taken: the line is drawn at the first number shown, so it stays out of reach of a viewer
/// that tries numbers below its own.
#[test]
fn the_first_number_a_viewer_is_shown_moves_up_when_retention_lets_go_of_what_it_started_at() {
    let mut attention = engine();
    attention
        .apply(&turn_completed(1, 1_000, 1), reading(0))
        .expect("the store records the decision");
    let admits_one = |candidate: SessionId| candidate == session(1);
    let phone = actor("device:phone");
    let viewer = device_from(&admits_one, NOON + 500);
    let first = attention
        .changed(&phone, &viewer, session(1), 100, 0, Content::Narrowed)
        .expect("the store is this owner's")
        .result
        .from_cursor
        .get();
    let numbering = attention
        .numbering(&phone, &viewer, session(1))
        .expect("the store is this owner's")
        .expect("a viewer with a bound is numbered");
    assert_eq!(numbering.cursor(first), Some(0));

    // More changes than the log retains, all inside the viewer's history.
    for sequence in 2..(2 + 600) {
        attention
            .apply(
                &turn_completed(sequence, 1_000 + sequence, sequence),
                reading(sequence),
            )
            .expect("the store records the decision");
    }
    let moved = attention
        .changed(&phone, &viewer, session(1), 100, 0, Content::Narrowed)
        .expect("the store is this owner's")
        .result
        .from_cursor
        .get();
    assert!(
        moved > first,
        "the first number moved up: {first} then {moved}"
    );
    let numbering = attention
        .numbering(&phone, &viewer, session(1))
        .expect("the store is this owner's")
        .expect("a viewer with a bound is numbered");
    assert_eq!(
        numbering.cursor(first),
        None,
        "the number it had is not taken"
    );
    assert!(numbering.cursor(moved).is_some(), "the number it has is");
}

/// KR-REQ-10.49: a viewer whose history starts after every change the log holds is told nothing of
/// the log: its position stays where it is, and the view does not say where the log ends.
#[test]
fn a_viewer_whose_history_starts_after_every_change_is_not_told_where_the_log_ends() {
    let mut attention = engine();
    for (sequence, version) in [(1_u64, 1_u64), (2, 2), (3, 3)] {
        attention
            .apply(
                &turn_completed(sequence, 1_000 * sequence, version),
                reading(0),
            )
            .expect("the store records the decision");
    }
    let admits_one = |candidate: SessionId| candidate == session(1);
    let phone = actor("device:phone");
    let late = device_from(&admits_one, NOON + 10_000);
    let page = attention
        .changed(&phone, &late, session(1), 100, 0, Content::Narrowed)
        .expect("the store is this owner's");
    assert!(page.result.changes.is_empty());
    assert!(!page.result.more);
    assert_eq!(
        page.result.to_cursor.get(),
        page.result.from_cursor.get(),
        "the position is the viewer's own, and not the number of changes the log has held"
    );
    let owner = attention
        .changed_as(&phone, 100, 0, Content::Narrowed)
        .expect("the store is this owner's");
    assert_eq!(owner.to_cursor, 6, "the owner is carried to the end");
}

/// KR-REQ-10.49: a range the host could not read, and a range retention took, are not dated, so a
/// viewer whose history has a bound is shown neither, and the owner is shown both.
#[test]
fn a_viewer_with_a_bound_is_shown_no_range_that_went_missing() {
    let mut attention = engine();
    attention
        .apply(&turn_completed(1, 1_000, 1), reading(0))
        .expect("the store records the decision");
    // Semantic sequences two to eight were evicted before the host could read them.
    attention
        .apply(&turn_completed(9, 9_000, 2), reading(120_000))
        .expect("the store records the decision");
    // And more changes than the log retains, so that retention takes the oldest.
    for sequence in 10..(10 + 600) {
        attention
            .apply(
                &turn_completed(sequence, 9_000 + sequence, 3),
                reading(120_000 + sequence),
            )
            .expect("the store records the decision");
    }
    let admits_one = |candidate: SessionId| candidate == session(1);
    let phone = actor("device:phone");
    let bounded = attention
        .changed(
            &phone,
            &device_from(&admits_one, NOON + 9_500),
            session(1),
            100,
            0,
            Content::Narrowed,
        )
        .expect("the store is this owner's");
    assert!(
        bounded.result.omitted.is_empty(),
        "{:?}",
        bounded.result.omitted
    );
    let whole = attention
        .changed(
            &phone,
            &device_from(&admits_one, 0),
            session(1),
            100,
            0,
            Content::Narrowed,
        )
        .expect("the store is this owner's");
    assert!(
        whole
            .result
            .omitted
            .iter()
            .any(|gap| gap.source == AttentionSource::Semantic),
        "a device whose history reaches every moment is shown what went missing: {:?}",
        whole.result.omitted
    );
    let owner = attention
        .changed_as(&phone, 100, 0, Content::Narrowed)
        .expect("the store is this owner's");
    assert!(
        owner
            .omitted
            .iter()
            .any(|gap| gap.from_sequence == U64::new(2)),
        "the owner is shown the range the host could not read: {:?}",
        owner.omitted
    );
}

/// A device that sees session 1 and manages automation, whose history reaches back to
/// `history_from_ms`.
fn automation_device_from(admits: &dyn Fn(SessionId) -> bool, history_from_ms: u64) -> Viewer<'_> {
    Viewer::Device(DeviceScope {
        grant_id: GrantId::new(Uuid::from_bytes([1; 16])),
        session_view: true,
        automation_manage: true,
        host_manage: false,
        items_readable: false,
        admits_session: admits,
        history_from_ms,
        change_set_floor: &|_| None,
        change_set_holds: &|_, _| false,
    })
}

/// A workflow paused by one of its own limits, as the environment's workflow journal records it.
fn workflow_paused(sequence: u64, at_ms: u64) -> SourceEvent {
    SourceEvent::new(
        EventCursor::new(AttentionSource::Automation, sequence),
        TimestampMs::new(NOON + at_ms),
        EventKind::AutomationPaused {
            subject: AttentionAutomationSubject::Workflow {
                workflow_id: WorkflowId::new(Uuid::from_bytes([4; 16])),
                revision: U64::new(2),
            },
            reason: "max_concurrent_runs".to_owned(),
            grant_id: Some(GrantId::new(Uuid::from_bytes([1; 16]))),
        },
    )
}

/// KR-REQ-10.49: a range of the retained events that the host could not read has no date, so the
/// inbox lists none to a viewer whose history has a bound, whether the range is in a session's
/// records or in the environment's workflow journal. An item the missing range could have settled
/// stays uncertain. The owner, and a device whose history reaches every moment, are told of both.
#[test]
fn a_viewer_with_a_bound_is_shown_no_gap_in_the_inbox() {
    let mut attention = engine();
    attention
        .apply(&approval(1, 1_000, "req-1"), reading(0))
        .expect("the store records the decision");
    // Receipt sequences two to eight were evicted before the host could read them.
    attention
        .apply(&approval(9, 9_000, "req-2"), reading(1_000))
        .expect("the store records the decision");
    // The workflow journal is found ahead of the store: what it still holds is replayed, and the
    // sequences between are a gap in the environment's own records.
    attention
        .apply(&workflow_paused(1, 2_000), reading(2_000))
        .expect("the store records the decision");
    attention
        .recover_source(
            Origin::Environment,
            AttentionSource::Automation,
            &[workflow_paused(5, 3_000)],
            5,
            reading(3_000),
        )
        .expect("the recovery is recorded");

    let admits_one = |candidate: SessionId| candidate == session(1);
    let phone = actor("device:phone");
    let everything = AttentionReadParams {
        session_id: Nullable::null(),
        include_acknowledged: true,
        max_items: U64::new(50),
        after: Nullable::null(),
    };
    let read = |viewer: &Viewer<'_>| {
        attention
            .read(&phone, viewer, &everything, reading(4_000), Content::Whole)
            .expect("the page is served")
            .result
    };
    let sources = |page: &AttentionReadResult| -> BTreeSet<AttentionSource> {
        page.gaps.iter().map(|gap| gap.source).collect()
    };
    let both = BTreeSet::from([AttentionSource::Receipts, AttentionSource::Automation]);

    assert_eq!(
        sources(&read(&Viewer::Owner)),
        both,
        "the owner is told of both ranges"
    );
    assert_eq!(
        sources(&read(&automation_device_from(&admits_one, 0))),
        both,
        "a device whose history reaches every moment is told of both"
    );
    let bounded = read(&automation_device_from(&admits_one, NOON + 500));
    assert!(
        bounded.gaps.is_empty(),
        "a range has no date, so a bounded viewer is told of none: {:?}",
        bounded.gaps
    );
    let first = key(
        &attention,
        AttentionRule::PendingApproval,
        &approval_subject("req-1"),
    );
    assert!(
        bounded
            .items
            .iter()
            .any(|item| item.key == first && item.uncertain),
        "the host still cannot say whether the missing range settled the first approval: {:?}",
        bounded.items
    );
}

/// KR-REQ-10.49: a page of one change is followed by `more` while a change the viewer reaches
/// follows, and by none once it does not.
#[test]
fn more_is_true_only_while_a_change_the_viewer_reaches_follows() {
    let mut attention = engine();
    for (sequence, version, at_ms) in [(1_u64, 1_u64, 3_000_u64), (2, 2, 4_000), (3, 3, 500)] {
        attention
            .apply(&turn_completed(sequence, at_ms, version), reading(0))
            .expect("the store records the decision");
    }
    let admits_one = |candidate: SessionId| candidate == session(1);
    let phone = actor("device:phone");
    let viewer = device_from(&admits_one, NOON + 2_000);
    let mut pages = Vec::new();
    loop {
        let page = attention
            .changed(&phone, &viewer, session(1), 1, 0, Content::Narrowed)
            .expect("the store is this owner's");
        // The number the viewer was shown is the one it sends back, and the store takes the log's.
        let next = attention
            .numbering(&phone, &viewer, session(1))
            .expect("the store is this owner's")
            .expect("a viewer with a bound is numbered")
            .cursor(page.result.to_cursor.get())
            .expect("the number was given to this viewer");
        let more = page.result.more;
        pages.push((page.result.changes.len(), more));
        attention
            .acknowledge_visit(&phone, &viewer, session(1), next, Vec::new())
            .expect("the store records the visit");
        if !more {
            break;
        }
        assert!(pages.len() < 10, "the pages end: {pages:?}");
    }
    assert_eq!(pages, vec![(1, true), (1, true), (1, true), (1, false)]);
}

/// KR-REQ-10.49: a position a viewer with a bound acknowledges is stored no further than the last
/// change it may be shown, so the next view does not give it where the log ends.
#[test]
fn an_acknowledgement_by_a_viewer_with_a_bound_is_stored_no_further_than_it_was_shown() {
    let mut attention = engine();
    for (sequence, version, at_ms) in [(1_u64, 1_u64, 3_000_u64), (2, 2, 4_000), (3, 3, 500)] {
        attention
            .apply(&turn_completed(sequence, at_ms, version), reading(0))
            .expect("the store records the decision");
    }
    let admits_one = |candidate: SessionId| candidate == session(1);
    let phone = actor("device:phone");
    let viewer = device_from(&admits_one, NOON + 2_000);
    let stored = attention
        .acknowledge_visit(&phone, &viewer, session(1), u64::MAX, Vec::new())
        .expect("the store records the visit");
    assert_eq!(
        stored.acknowledged_cursor.get(),
        4,
        "after the last change it may be shown, and not at the end of the log, which is 6"
    );
    let next = attention
        .changed(&phone, &viewer, session(1), 100, 0, Content::Narrowed)
        .expect("the store is this owner's");
    let numbering = attention
        .numbering(&phone, &viewer, session(1))
        .expect("the store is this owner's")
        .expect("a viewer with a bound is numbered");
    assert_eq!(
        next.result.from_cursor.get(),
        numbering.shown(4),
        "the next view starts where it was stored, in the numbers the viewer is shown"
    );
    assert_eq!(numbering.cursor(next.result.from_cursor.get()), Some(4));

    // A viewer that reaches every moment is stored where it says, up to the end of the log.
    let everyone = actor("device:tablet");
    let stored = attention
        .acknowledge_visit(
            &everyone,
            &device_from(&admits_one, 0),
            session(1),
            u64::MAX,
            Vec::new(),
        )
        .expect("the store records the visit");
    assert_eq!(stored.acknowledged_cursor.get(), 6);
}

/// KR-REQ-10.49: a review subject whose current version was recorded before a viewer's history
/// starts is answered as one the store never held, by a read and by an acknowledgement alike.
#[test]
fn a_review_subject_recorded_before_the_viewers_history_is_answered_as_one_never_held() {
    let turn = |sequence: u64, at_ms: u64, name: &str, version: u64| {
        event(
            AttentionSource::Semantic,
            sequence,
            at_ms,
            EventKind::TurnCompleted {
                session_id: session(1),
                turn_id: AgentTurnId::new(name).expect("an identifier"),
                version,
                change_set: None,
                summary: "rewrote the parser".to_owned(),
            },
        )
    };
    let mut attention = engine();
    for (sequence, at_ms, name, version) in [
        (1_u64, 1_000_u64, "before", 1_u64),
        (2, 3_000, "after", 1),
        (3, 1_500, "moved", 1),
        (4, 3_500, "moved", 2),
    ] {
        attention
            .apply(&turn(sequence, at_ms, name, version), reading(0))
            .expect("the store records the decision");
    }
    let subject = |name: &str| ReviewSubject::CompletedTurn {
        session_id: session(1),
        turn_id: AgentTurnId::new(name).expect("an identifier"),
    };
    let admits_one = |candidate: SessionId| candidate == session(1);
    let phone = actor("device:phone");
    let viewer = device_from(&admits_one, NOON + 2_000);

    let listed = attention
        .review_states(&phone, &viewer, Some(session(1)), None, MAX_REVIEW_SUBJECTS)
        .expect("a page that starts at the oldest is never a continuation")
        .0;
    let names: Vec<_> = listed.iter().map(|state| state.subject.clone()).collect();
    assert_eq!(names, vec![subject("after"), subject("moved")]);
    let token_of = |attention: &Attention, name: &str, version: u64| {
        attention
            .engine()
            .expect("the store is this owner's")
            .key_secret()
            .turn_token(
                &kr_attention::review::subject_key(&subject(name)),
                version,
                NOON + 2_000,
            )
    };
    assert_eq!(
        listed[1].current_version.get(),
        token_of(&attention, "moved", 2),
        "a subject with versions before and after the bound is at the version in reach"
    );
    assert!(
        attention
            .review_state(&phone, &viewer, &subject("before"))
            .expect("the store is this owner's")
            .is_none()
    );
    assert!(matches!(
        attention.acknowledge_review(&phone, &viewer, &subject("before"), 99, reading(0)),
        Err(kr_attention::Error::UnknownReviewSubject { .. })
    ));
    let shown_one = token_of(&attention, "after", 1);
    attention
        .acknowledge_review(&phone, &viewer, &subject("after"), shown_one, reading(0))
        .expect("a subject in reach is acknowledged");
    assert!(matches!(
        attention.review_states(
            &phone,
            &viewer,
            Some(session(1)),
            Some(&subject("before")),
            MAX_REVIEW_SUBJECTS
        ),
        Err(kr_attention::Error::UnknownContinuation { .. })
    ));
    assert_eq!(
        review_states(&attention, "local:501", session(1)).len(),
        3,
        "the owner is shown all of them"
    );
}

/// KR-REQ-25.04, the part about the comparison: what changed since a visit is what the log holds
/// after the cursor the actor acknowledged (six changes for three turns), nothing once the actor
/// has visited to the end, and the changes after that when more arrive. Not shown here: the
/// markers for history that is missing, which the case on a lost range shows.
#[test]
fn changed_since_a_visit_compares_the_acknowledged_cursor_with_the_current_events() {
    let mut attention = engine();
    for (sequence, version) in [(1_u64, 1_u64), (2, 2), (3, 3)] {
        attention
            .apply(
                &turn_completed(sequence, 1_000 * sequence, version),
                reading(0),
            )
            .expect("the store records the decision");
    }
    let all = attention
        .changed_as(&actor("local:501"), 100, 0, Content::Whole)
        .expect("the store is this owner's");
    assert_eq!(all.from_cursor, 0);
    assert_eq!(
        all.changes.len(),
        6,
        "a turn and its change set, three times"
    );
    assert!(!all.more);

    attention
        .visit_as(&actor("local:501"), all.to_cursor, Vec::new())
        .expect("the store records the visit");
    let nothing = attention
        .changed_as(&actor("local:501"), 100, 0, Content::Whole)
        .expect("the store is this owner's");
    assert!(nothing.changes.is_empty());
    assert!(nothing.omitted.is_empty());

    attention
        .apply(&turn_completed(4, 4_000, 4), reading(0))
        .expect("the store records the decision");
    let latest = attention
        .changed_as(&actor("local:501"), 100, 0, Content::Whole)
        .expect("the store is this owner's");
    assert_eq!(latest.changes.len(), 2);
    assert_eq!(latest.from_cursor, all.to_cursor);
}

#[test]
fn a_visit_cursor_never_goes_backwards() {
    let mut attention = engine();
    attention
        .apply(&turn_completed(1, 1_000, 1), reading(0))
        .expect("the store records the decision");
    attention
        .visit_as(&actor("local:501"), 2, Vec::new())
        .expect("the store records the visit");
    let visit = attention
        .visit_as(&actor("local:501"), 0, Vec::new())
        .expect("the store records the visit");
    assert_eq!(visit.acknowledged_cursor, U64::new(2));
    assert_eq!(visit.revision, U64::new(2), "each visit is a revision");
}

/// KR-REQ-18.02: what a summary is written from is the interval from the cursor an actor has
/// acknowledged to the cursor the log has reached, frozen when it is read, with the changes the log
/// retains in it. Retention and further changes move the head and the oldest change, and
/// nothing moves the first cursor but the actor's own visit.
#[test]
fn a_summary_is_written_from_the_interval_since_the_acknowledged_cursor() {
    let mut attention = engine();
    let owner = actor("local:501");
    let nothing = attention
        .summary_source(&owner, session(1))
        .expect("the store is this owner's");
    assert_eq!((nothing.from_cursor, nothing.head), (0, 0));
    assert!(nothing.changes.is_empty());

    for (sequence, version) in [(1_u64, 1_u64), (2, 2), (3, 3)] {
        attention
            .apply(
                &turn_completed(sequence, 1_000 * sequence, version),
                reading(0),
            )
            .expect("the store records the decision");
    }
    let source = attention
        .summary_source(&owner, session(1))
        .expect("the store is this owner's");
    assert_eq!((source.from_cursor, source.head), (0, 6));
    assert_eq!(
        source
            .changes
            .iter()
            .map(|change| change.cursor)
            .collect::<Vec<_>>(),
        vec![0, 1, 2, 3, 4, 5],
        "every retained change, oldest first"
    );

    attention
        .visit_as(&owner, 3, Vec::new())
        .expect("the store records the visit");
    let after = attention
        .summary_source(&owner, session(1))
        .expect("the store is this owner's");
    assert_eq!((after.from_cursor, after.head), (3, 6));
    assert_eq!(after.changes.len(), 3);
    assert_eq!(
        attention
            .summary_source(&actor("local:502"), session(1))
            .expect("the store is this owner's")
            .from_cursor,
        0,
        "what one actor has seen says nothing of another's"
    );

    // The session goes on changing: the head moves and the first cursor stays, and so does it when
    // retention takes the changes from before the acknowledged cursor and then beyond it.
    for sequence in 4..=504_u64 {
        attention
            .apply(
                &turn_completed(sequence, 1_000 * sequence, sequence),
                reading(0),
            )
            .expect("the store records the decision");
    }
    let later = attention
        .summary_source(&owner, session(1))
        .expect("the store is this owner's");
    assert_eq!(
        later.from_cursor, 3,
        "retention does not move the first cursor"
    );
    assert_eq!(later.head, 1_008);
    let oldest = later
        .changes
        .first()
        .map(|change| change.cursor)
        .expect("a change");
    assert_eq!(
        later.changes.len() as u64,
        later.head - oldest,
        "every change the log still retains, and the range it took is the view's omitted range"
    );
    assert!(
        oldest > 3,
        "the changes from the first cursor to {oldest} were taken"
    );
}

/// KR-REQ-25.04, the part about omitted history: when a retained source lost a range of events,
/// what changed since a visit states the range (its source and the sequences it spans) and does not
/// close over it, still shows what survived, and does not state it again to an actor that has
/// visited past it.
#[test]
fn a_range_a_retained_source_lost_is_shown_in_what_changed_since_a_visit() {
    let mut attention = engine();
    attention
        .apply(&turn_completed(1, 1_000, 1), reading(0))
        .expect("the store records the decision");
    // Semantic sequences two to eight were evicted before the host could read them.
    attention
        .apply(&turn_completed(9, 9_000, 2), reading(120_000))
        .expect("the store records the decision");
    let changed = attention
        .changed_as(&actor("local:501"), 100, 0, Content::Whole)
        .expect("the store is this owner's");
    let omitted = changed
        .omitted
        .iter()
        .find(|gap| gap.source == AttentionSource::Semantic && gap.from_sequence == U64::new(2))
        .expect("the missing range is stated rather than closed over");
    assert_eq!(omitted.to_sequence, Nullable::some(U64::new(9)));
    assert!(
        !changed.changes.is_empty(),
        "and what did survive is still shown"
    );

    // An actor that has already visited past the gap is not told about it again.
    attention
        .visit_as(&actor("local:501"), changed.to_cursor, Vec::new())
        .expect("the store records the visit");
    assert!(
        attention
            .changed_as(&actor("local:501"), 100, 0, Content::Whole)
            .expect("the store is this owner's")
            .omitted
            .is_empty()
    );
}

// ----- Gaps --------------------------------------------------------------------------------

#[test]
fn a_gap_in_the_retained_events_is_never_an_answered_approval() {
    let mut attention = engine();
    attention
        .apply(&approval(1, 1_000, "req-1"), reading(0))
        .expect("the store records the decision");
    // The records that would have said what happened to it were evicted.
    let outcomes = attention
        .apply(&approval(9, 9_000, "req-2"), reading(1_000))
        .expect("the store records the decision");
    assert!(
        outcomes
            .iter()
            .any(|outcome| matches!(outcome, Outcome::GapRecorded { .. })),
        "the missing range is stated: {outcomes:?}"
    );
    let first = whole_inbox(&attention)
        .into_iter()
        .find(|item| {
            item.key
                == key(
                    &attention,
                    AttentionRule::PendingApproval,
                    &approval_subject("req-1"),
                )
        })
        .expect("the first approval is still in the inbox");
    assert!(
        first.uncertain,
        "the host cannot say whether the missing range answered it"
    );
    let gaps = attention.gaps().expect("the store is this owner's");
    assert_eq!(gaps.len(), 1);
    assert_eq!(gaps[0].from_sequence, U64::new(2));
    assert_eq!(gaps[0].to_sequence, Nullable::some(U64::new(9)));
}

#[test]
fn a_gap_in_one_source_does_not_cast_doubt_on_another_source_s_items() {
    let mut attention = engine();
    attention
        .apply(&approval(1, 1_000, "req-1"), reading(0))
        .expect("the store records the decision");
    attention
        .apply(&notice(1, 1_000, "build finished", false), reading(0))
        .expect("the store records the decision");
    attention
        .apply(&notice(9, 9_000, "build failed", false), reading(1_000))
        .expect("the store records the decision");
    let approval_item = whole_inbox(&attention)
        .into_iter()
        .find(|item| item.rule == AttentionRule::PendingApproval)
        .expect("the approval is in the inbox");
    assert!(
        !approval_item.uncertain,
        "a range of terminal notices says nothing about an approval"
    );
    assert_eq!(approval_item.source, AttentionSource::Receipts);
}

#[test]
fn a_first_record_past_the_start_of_a_source_says_what_it_missed() {
    let mut attention = engine();
    let outcomes = attention
        .apply(&approval(9, 9_000, "req-9"), reading(0))
        .expect("the store records the decision");
    let gap = outcomes
        .iter()
        .find_map(|outcome| match outcome {
            Outcome::GapRecorded { gap } => Some(*gap),
            _ => None,
        })
        .expect("the missing prefix is stated");
    assert_eq!(gap.from_sequence, U64::new(1));
    assert_eq!(gap.to_sequence, Nullable::some(U64::new(9)));

    // A host that knows the engine is starting partway through says so instead.
    let mut attention = engine();
    attention
        .start_from(one(), AttentionSource::Receipts, 8)
        .expect("the store records the cursor");
    let outcomes = attention
        .apply(&approval(9, 9_000, "req-9"), reading(0))
        .expect("the store records the decision");
    assert!(
        !outcomes
            .iter()
            .any(|outcome| matches!(outcome, Outcome::GapRecorded { .. })),
        "nothing was missed: {outcomes:?}"
    );
}

// ----- Reconstruction ----------------------------------------------------------------------

fn replayable_events() -> Vec<SourceEvent> {
    vec![
        approval(1, 1_000, "req-1"),
        approval(2, 2_000, "req-2"),
        approval_resolved(3, 3_000, "req-1"),
        turn_completed(1, 4_000, 1),
        notice(1, 5_000, "build finished", false),
    ]
}

#[test]
fn replaying_the_retained_events_twice_gives_one_inbox() {
    let mut attention = engine();
    let events = replayable_events();
    attention
        .rebuild(&events, reading(0))
        .expect("the store records the rebuild");
    let once = whole_inbox(&attention);
    let changes_once = attention
        .changed_as(&actor("local:501"), 100, 0, Content::Whole)
        .expect("the store is this owner's")
        .changes;

    let again = attention
        .rebuild(&events, reading(1_000))
        .expect("the store records the rebuild");
    assert!(again.is_empty(), "nothing was consumed twice: {again:?}");
    assert_eq!(whole_inbox(&attention), once);
    assert_eq!(
        attention
            .changed_as(&actor("local:501"), 100, 0, Content::Whole)
            .expect("the store is this owner's")
            .changes,
        changes_once
    );
}

#[test]
fn a_rebuild_announces_nothing_and_keeps_each_item_s_own_age() {
    let mut attention = engine();
    // The events are an hour old by the time the host reads them back.
    let now = reading(3_600_000);
    let outcomes = attention
        .rebuild(&replayable_events(), now)
        .expect("the store records the rebuild");
    assert!(
        !outcomes.iter().any(|outcome| matches!(
            outcome,
            Outcome::Notified { .. } | Outcome::Deferred { .. } | Outcome::Released { .. }
        )),
        "history is not a notification: {outcomes:?}"
    );
    for item in whole_inbox(&attention) {
        assert_eq!(item.notification, NotificationState::Pending);
    }
    // And the first tick after it decides what still needs saying.
    let decided = attention
        .tick_all(now)
        .expect("the store records the decision");
    assert!(
        decided
            .iter()
            .any(|outcome| matches!(outcome, Outcome::Notified { .. })),
        "the approval that is still outstanding is announced: {decided:?}"
    );
}

#[test]
fn a_rebuild_from_nothing_holds_the_same_items_as_the_live_engine() {
    let mut live = engine();
    let events = replayable_events();
    for source in &events {
        live.apply(source, reading(0))
            .expect("the store records the decision");
    }

    let mut rebuilt = engine();
    rebuilt
        .rebuild(&events, reading(0))
        .expect("the store records the rebuild");

    // Two stores derive their keys under two secrets, so what is compared is the conditions the
    // items stand for rather than the names this store happened to give them.
    let conditions = |attention: &Attention| -> Vec<(AttentionRule, String, AttentionLevel)> {
        let mut held: Vec<_> = whole_inbox(attention)
            .into_iter()
            .map(|item| (item.rule, item.summary.0.unwrap_or_default(), item.level))
            .collect();
        held.sort();
        held
    };
    assert_eq!(conditions(&rebuilt), conditions(&live));
    assert_eq!(
        review_states(&rebuilt, "local:501", session(1)),
        review_states(&live, "local:501", session(1))
    );
    assert_eq!(
        rebuilt
            .changed_as(&actor("local:501"), 100, 0, Content::Whole)
            .expect("the store is this owner's")
            .changes,
        live.changed_as(&actor("local:501"), 100, 0, Content::Whole)
            .expect("the store is this owner's")
            .changes
    );
}

#[test]
fn a_replay_that_starts_past_the_consumed_cursor_records_the_range_it_skipped() {
    let mut attention = engine();
    attention
        .apply(&approval(1, 1_000, "req-1"), reading(0))
        .expect("the store records the decision");
    let outcomes = attention
        .rebuild(&[approval(5, 5_000, "req-5")], reading(1_000))
        .expect("the store records the rebuild");
    let gap = outcomes
        .iter()
        .find_map(|outcome| match outcome {
            Outcome::GapRecorded { gap } => Some(*gap),
            _ => None,
        })
        .expect("the skipped range is stated");
    assert_eq!(gap.from_sequence, U64::new(2));
    assert_eq!(gap.to_sequence, Nullable::some(U64::new(5)));
}

#[test]
fn the_state_comes_back_as_it_was_after_the_store_is_reopened() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    let items;
    let states;
    {
        let mut attention =
            Attention::open(&path, reading(0), &opener()).expect("the feature store opens");
        attention
            .rebuild(&replayable_events(), reading(0))
            .expect("the store records the rebuild");
        attention
            .review_as(&actor("local:501"), &turn_subject(), 1, reading(1_000))
            .expect("the version is one the host holds");
        attention
            .acknowledge_keys(
                &actor("local:501"),
                &[key(
                    &attention,
                    AttentionRule::PendingApproval,
                    &approval_subject("req-2"),
                )],
                reading(1_000),
            )
            .expect("the store records the acknowledgement");
        attention
            .set_quiet_hours(Some(quiet_over_noon()))
            .expect("the store records the window");
        items = whole_inbox(&attention);
        states = review_states(&attention, "local:501", session(1));
        assert_eq!(
            attention
                .revision(&actor("local:501"))
                .expect("the store is this owner's"),
            2
        );
    }

    let reopened =
        Attention::open(&path, reading(10_000), &opener()).expect("the feature store reopens");
    assert_eq!(whole_inbox(&reopened), items);
    assert_eq!(review_states(&reopened, "local:501", session(1)), states);
    assert_eq!(
        reopened
            .engine()
            .expect("the store is this owner's")
            .quiet_hours(),
        Some(&quiet_over_noon()),
        "the configured window survives"
    );
    assert_eq!(
        reopened
            .engine()
            .expect("the store is this owner's")
            .consumed(one(), AttentionSource::Receipts),
        Some(3),
        "the consumed cursors survive, so a replay is still idempotent"
    );
    assert_eq!(
        reopened
            .revision(&actor("local:501"))
            .expect("the store is this owner's"),
        2,
        "and so does the per-actor revision"
    );
}

#[test]
fn an_item_restored_after_a_restart_keeps_the_time_it_had_already_waited() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    {
        let mut attention =
            Attention::open(&path, reading(0), &opener()).expect("the feature store opens");
        // The producer vouched for the clock its record was stamped on, which is what lets the
        // interval be measured against a later reading rather than started again.
        attention
            .apply(
                &SourceEvent::anchored(
                    EventCursor::new(AttentionSource::Semantic, 1),
                    TimestampMs::new(NOON),
                    kr_attention::time::Anchor::new(boot(), 0),
                    EventKind::AdapterFailed {
                        plugin_id: PluginId::new("git").expect("an identifier"),
                        session_id: Some(session(1)),
                        detail: "the helper exited".to_owned(),
                    },
                ),
                reading(0),
            )
            .expect("the store records the decision");
        assert_eq!(
            whole_inbox(&attention).remove(0).level,
            AttentionLevel::Notable
        );
    }
    // The process restarted inside the same boot. The continuous clock did not restart with it,
    // so the failure has stood for exactly as long as that clock says.
    let after_restart = HostReading::new(boot(), ADAPTER_ESCALATION_MS, NOON + 1_000, true);
    let mut reopened =
        Attention::open(&path, after_restart, &opener()).expect("the feature store reopens");
    let climbed = reopened
        .tick_all(after_restart)
        .expect("the store records the decision");
    assert!(
        climbed.iter().any(|outcome| matches!(
            outcome,
            Outcome::Escalated {
                to: AttentionLevel::Urgent,
                ..
            }
        )),
        "the ladder is where the continuous clock says it should be: {climbed:?}"
    );
}

#[test]
fn an_interval_is_never_measured_across_a_clock_somebody_can_set() {
    // The one thing a trusted wall clock does not establish: that two of its readings are on one
    // scale. It stays trusted across a step forward, so an interval worked out between two of its
    // readings can be an hour where two seconds passed, and the same condition is announced twice
    // inside the minute it should have been folded into.
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    {
        let mut attention =
            Attention::open(&path, HostReading::new(boot(), 0, NOON, true), &opener())
                .expect("the feature store opens");
        attention
            .apply(
                &notice(1, 1_000, "build finished", false),
                HostReading::new(boot(), 10_000, NOON, true),
            )
            .expect("the store records the decision");
        assert_eq!(
            attention
                .awaiting_delivery()
                .expect("the store is this owner's"),
            1,
            "it went out at once"
        );
    }

    // The machine rebooted two seconds later and its wall clock was stepped an hour forward. Both
    // readings are trusted; neither says anything about the other.
    let stepped = HostReading::new(next_boot(), 12_000, NOON + 3_602_000, true);
    let mut reopened =
        Attention::open(&path, stepped, &opener()).expect("the feature store reopens");
    let repeated = reopened
        .apply(&notice(2, 2_000, "build finished", false), stepped)
        .expect("the store records the decision");
    assert!(
        notified(&repeated).is_empty(),
        "the repeat is folded into the item rather than announced an hour early: {repeated:?}"
    );
    // The item's own age starts again for the same reason, so nothing has climbed a ladder it did
    // not climb.
    assert_eq!(
        whole_inbox(&reopened)[0].level,
        AttentionLevel::Informational
    );
}

#[test]
fn a_write_that_fails_leaves_the_engine_where_it_was() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    let mut attention =
        Attention::open(&path, reading(0), &opener()).expect("the feature store opens");
    attention
        .apply(&approval(1, 1_000, "req-1"), reading(0))
        .expect("the store records the decision");
    let before = whole_inbox(&attention);

    // Somebody else is holding the store for writing.
    let blocker = rusqlite::Connection::open(&path).expect("a second connection");
    blocker
        .execute_batch("BEGIN EXCLUSIVE")
        .expect("the lock is taken");

    let refused = attention.apply(&approval(2, 2_000, "req-2"), reading(61_000));
    assert!(
        refused.is_err(),
        "the write could not happen, so neither could the decision"
    );
    assert_eq!(
        whole_inbox(&attention),
        before,
        "a decision this host could not write down did not happen"
    );
    assert_eq!(
        attention
            .engine()
            .expect("the store is this owner's")
            .consumed(one(), AttentionSource::Receipts),
        Some(1),
        "so the same record can be offered again"
    );

    blocker
        .execute_batch("COMMIT")
        .expect("the lock is released");
    let outcomes = attention
        .apply(&approval(2, 2_000, "req-2"), reading(61_000))
        .expect("the store records the decision the second time");
    assert_eq!(
        raised(&outcomes),
        BTreeSet::from([AttentionRule::PendingApproval]),
        "and the retry raises what the refused attempt would have: {outcomes:?}"
    );
}

#[test]
fn a_stored_value_this_build_cannot_read_back_exactly_is_refused() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    {
        let mut attention =
            Attention::open(&path, reading(0), &opener()).expect("the feature store opens");
        attention
            .apply(&turn_completed(1, 1_000, 1), reading(0))
            .expect("the store records the decision");
    }
    // A version no unsigned reader wrote. Reading it back as nought would close review work the
    // host had not done, so the store refuses it.
    let connection = rusqlite::Connection::open(&path).expect("a second connection");
    connection
        .execute("UPDATE attention_review_subjects SET version = -3", [])
        .expect("the row is written");
    drop(connection);
    assert!(
        Attention::open(&path, reading(0), &opener()).is_err(),
        "a value that cannot come back as it went in is refused"
    );
}

// ----- Log views ---------------------------------------------------------------------------

fn view(id: &str, offset: u64, filter: &str) -> LogViewState {
    LogViewState {
        view_id: id.to_owned(),
        source_offset: U64::new(offset),
        filter: filter.to_owned(),
    }
}

/// KR-REQ-25.27: a log view keeps its source offset and its filter across a reconnect: the store
/// is opened again and the view comes back as it was, with no gap.
#[test]
fn a_log_view_keeps_its_offset_and_filter_across_a_reconnect() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    {
        let mut attention =
            Attention::open(&path, reading(0), &opener()).expect("the feature store opens");
        attention
            .visit_as(
                &actor("local:501"),
                0,
                vec![view("build", 4_096, "level=error")],
            )
            .expect("the store records the visit");
    }
    let reopened =
        Attention::open(&path, reading(10_000), &opener()).expect("the feature store reopens");
    let changed = reopened
        .changed_as(&actor("local:501"), 100, 0, Content::Whole)
        .expect("the store is this owner's");
    assert_eq!(changed.views.len(), 1);
    assert_eq!(changed.views[0].view.source_offset, U64::new(4_096));
    assert_eq!(changed.views[0].view.filter, "level=error");
    assert!(changed.views[0].gap.as_ref().is_none());
}

/// KR-REQ-25.27: switching to another view keeps the source offset and the filter of both.
#[test]
fn switching_to_another_view_loses_neither_one_s_position() {
    let mut attention = engine();
    attention
        .visit_as(
            &actor("local:501"),
            0,
            vec![view("build", 10, "level=error")],
        )
        .expect("the store records the visit");
    attention
        .visit_as(&actor("local:501"), 0, vec![view("deploy", 99, "unit=web")])
        .expect("the store records the visit");
    let changed = attention
        .changed_as(&actor("local:501"), 100, 0, Content::Whole)
        .expect("the store is this owner's");
    let mut held: Vec<_> = changed
        .views
        .iter()
        .map(|retained| {
            (
                retained.view.view_id.clone(),
                retained.view.source_offset.get(),
                retained.view.filter.clone(),
            )
        })
        .collect();
    held.sort();
    assert_eq!(
        held,
        vec![
            ("build".to_owned(), 10, "level=error".to_owned()),
            ("deploy".to_owned(), 99, "unit=web".to_owned()),
        ]
    );
}

#[test]
fn the_view_a_client_used_last_is_the_one_the_bound_keeps() {
    let mut attention = engine();
    let bound = usize::try_from(MAX_RETAINED_LOG_VIEWS).expect("a small bound");
    for index in 0..bound {
        attention
            .visit_as(
                &actor("local:501"),
                0,
                vec![view(&format!("view-{index}"), index as u64, "")],
            )
            .expect("the store records the visit");
    }
    // The oldest view is used again, and then one more view is opened.
    attention
        .visit_as(
            &actor("local:501"),
            0,
            vec![view("view-0", 500, "level=warn")],
        )
        .expect("the store records the visit");
    attention
        .visit_as(&actor("local:501"), 0, vec![view("view-new", 1, "")])
        .expect("the store records the visit");

    let changed = attention
        .changed_as(&actor("local:501"), 100, 0, Content::Whole)
        .expect("the store is this owner's");
    let ids: Vec<_> = changed
        .views
        .iter()
        .map(|retained| retained.view.view_id.clone())
        .collect();
    assert_eq!(ids.len(), bound);
    assert!(
        ids.contains(&"view-0".to_owned()),
        "the view the client just used is kept: {ids:?}"
    );
    assert!(
        !ids.contains(&"view-1".to_owned()),
        "the least used one goes"
    );
}

/// KR-REQ-25.27: a view whose range retention took is served from the oldest byte still held with
/// its filter kept, and the evicted range is stated as a gap.
///
/// KR-REQ-25.04, the part about omitted history: that gap is the marker the view of what changed
/// since the last visit carries for output retention took, from the offset the view was reading to
/// the oldest byte still held. Not shown here: the marker for events the retained source lost,
/// which the case on a lost range shows.
#[test]
fn a_view_whose_range_retention_took_is_served_from_the_oldest_byte_and_told_about_the_gap() {
    let mut attention = engine();
    attention
        .visit_as(
            &actor("local:501"),
            0,
            vec![view("build", 100, "level=error")],
        )
        .expect("the store records the visit");
    // Retention has moved the oldest readable output past where the view was reading.
    let changed = attention
        .changed_as(&actor("local:501"), 100, 500, Content::Whole)
        .expect("the store is this owner's");
    let retained = &changed.views[0];
    assert_eq!(retained.view.source_offset, U64::new(500));
    assert_eq!(retained.view.filter, "level=error", "the filter is kept");
    assert_eq!(retained.requested_offset, Nullable::some(U64::new(100)));
    let gap = retained.gap.as_ref().expect("the evicted range is stated");
    assert_eq!(gap.from_cursor, U64::new(100));
    assert_eq!(gap.to_cursor, U64::new(500));
}

// ----- The delivery handoff -----------------------------------------------------------------

#[test]
fn a_decided_announcement_waits_to_be_taken_and_survives_a_restart() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    {
        let mut attention =
            Attention::open(&path, reading(0), &opener()).expect("the feature store opens");
        attention
            .apply(&approval(1, 1_000, "req-1"), reading(0))
            .expect("the store records the decision");
        assert_eq!(
            attention
                .awaiting_delivery()
                .expect("the store is this owner's"),
            1
        );
        assert!(whole_inbox(&attention)[0].awaiting_delivery);
    }
    // The host died before it sent anything. The decision is still there to be taken.
    let mut reopened =
        Attention::open(&path, reading(10_000), &opener()).expect("the feature store reopens");
    assert_eq!(
        reopened
            .awaiting_delivery()
            .expect("the store is this owner's"),
        1
    );
    let taken = reopened
        .take_announcements(&|_| true)
        .expect("the store is this owner's");
    assert_eq!(taken.len(), 1);
    assert_eq!(taken[0].rule, AttentionRule::PendingApproval);
    assert_eq!(
        reopened
            .awaiting_delivery()
            .expect("the store is this owner's"),
        1,
        "asking forgets nothing: a consumer that died between the asking and its own record gets \
         the same answer again"
    );
    reopened
        .settle_announcements(&[(taken[0].key.clone(), taken[0].number)])
        .expect("the store records that it was settled");
    assert_eq!(
        reopened
            .awaiting_delivery()
            .expect("the store is this owner's"),
        0
    );
    assert!(!whole_inbox(&reopened)[0].awaiting_delivery);
}

#[test]
fn a_release_quiet_hours_let_through_is_an_announcement_waiting_to_be_taken() {
    let mut attention = engine();
    attention
        .set_quiet_hours(Some(quiet_over_noon()))
        .expect("the store records the window");
    attention
        .apply(&approval(1, 1_000, "req-1"), reading(0))
        .expect("the store records the decision");
    assert_eq!(
        attention
            .awaiting_delivery()
            .expect("the store is this owner's"),
        0,
        "nothing has gone out yet"
    );
    attention
        .set_quiet_hours(None)
        .expect("the store records the window");
    attention
        .tick_all(reading(1_000))
        .expect("the store records the decision");
    assert_eq!(
        attention
            .awaiting_delivery()
            .expect("the store is this owner's"),
        1,
        "the released announcement is waiting to be taken rather than lost"
    );
}

// ----- Deadlines and escalation across calls -------------------------------------------------

#[test]
fn an_item_nobody_has_decided_about_is_due_now() {
    let mut attention = engine();
    let now = reading(3_600_000);
    attention
        .rebuild(&[approval(1, 1_000, "req-1")], now)
        .expect("the store records the rebuild");
    assert_eq!(
        attention
            .engine()
            .expect("the store is this owner's")
            .next_deadline(now),
        Some(now.continuous_ms),
        "a rebuilt item still owes a decision, so the host wakes for it at once"
    );
}

#[test]
fn an_escalation_waits_out_the_de_duplication_window() {
    let mut attention = engine();
    attention
        .apply(&adapter_failed(1, 1_000), reading(0))
        .expect("the store records the decision");
    // The same failure again, one second before the ladder is due, which announces it.
    attention
        .apply(
            &adapter_failed(2, ADAPTER_ESCALATION_MS - 1_000),
            reading(ADAPTER_ESCALATION_MS - 1_000),
        )
        .expect("the store records the decision");

    let climbed = attention
        .tick_all(reading(ADAPTER_ESCALATION_MS))
        .expect("the store records the decision");
    assert!(
        climbed
            .iter()
            .any(|outcome| matches!(outcome, Outcome::Escalated { .. })),
        "the level moves at once: {climbed:?}"
    );
    assert!(
        notified(&climbed).is_empty(),
        "but the announcement waits out the window: {climbed:?}"
    );
    let deadline = attention
        .engine()
        .expect("the store is this owner's")
        .next_deadline(reading(ADAPTER_ESCALATION_MS))
        .expect("the held announcement is a deadline");
    assert_eq!(deadline, ADAPTER_ESCALATION_MS - 1_000 + 60_000);
    let due = attention
        .tick_all(reading(deadline))
        .expect("the store records the decision");
    assert_eq!(notified(&due).len(), 1, "and goes out when it ends");
}

#[test]
fn a_replayed_occurrence_outside_the_window_is_decided_after_the_rebuild() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    let later = command(2, 120_000, "cargo test", 101);
    {
        let mut attention =
            Attention::open(&path, reading(0), &opener()).expect("the feature store opens");
        attention
            .apply(&command(1, 1_000, "cargo test", 101), reading(0))
            .expect("the store records the decision");
        let taken = attention
            .take_announcements(&|_| true)
            .expect("the store is this owner's");
        attention
            .settle_announcements(
                &taken
                    .iter()
                    .map(|announcement| (announcement.key.clone(), announcement.number))
                    .collect::<Vec<_>>(),
            )
            .expect("the store records that it was settled");
    }
    // The host restarts and replays the retained events, which now include a later failure of the
    // same command. The rule announces once, so nothing but the new occurrence owes a decision.
    let now = reading(180_000);
    let mut reopened = Attention::open(&path, now, &opener()).expect("the feature store reopens");
    reopened
        .rebuild(&[command(1, 1_000, "cargo test", 101), later], now)
        .expect("the store records the rebuild");
    assert_eq!(
        reopened
            .engine()
            .expect("the store is this owner's")
            .next_deadline(now),
        Some(now.continuous_ms),
        "the new occurrence owes a decision"
    );
    let decided = reopened
        .tick_all(now)
        .expect("the store records the decision");
    assert_eq!(
        notified(&decided).len(),
        1,
        "and it is announced rather than hidden behind the earlier one: {decided:?}"
    );
}

// ----- Bounds -------------------------------------------------------------------------------

#[test]
fn a_fresh_notice_does_not_displace_an_urgent_approval_merely_by_being_newest() {
    let mut attention = engine();
    let bound = MAX_RETAINED_ATTENTION_ITEMS;
    for index in 0..bound {
        attention
            .apply(
                &approval(index + 1, 1_000 + index, &format!("req-{index}")),
                reading(index * 61_000),
            )
            .expect("the store records the decision");
    }
    deliver(&mut attention);
    assert_eq!(
        whole_inbox(&attention).len(),
        usize::try_from(bound).expect("a small bound")
    );
    attention
        .apply(
            &notice(1, 9_000_000, "build finished", false),
            reading(bound * 61_000),
        )
        .expect("the store records the decision");
    // The notice's own decision is taken first: a decision nobody has recorded is work in flight,
    // and weighing the item against the rest is what happens once it is a record of a condition.
    deliver(&mut attention);
    // Past the notice's own de-duplication window, so its item is a record of a condition rather
    // than the only thing that remembers the window.
    let outcomes = attention
        .tick_all(reading(bound * 61_000 + DEDUPLICATION_WINDOW_MS + 1))
        .expect("the store records the decision");
    assert!(
        outcomes
            .iter()
            .any(|outcome| matches!(outcome, Outcome::Dropped { .. })),
        "something had to go: {outcomes:?}"
    );
    assert!(
        !whole_inbox(&attention)
            .iter()
            .any(|item| item.rule == AttentionRule::ApplicationNotice),
        "and the least urgent thing in the inbox is the notice that had just arrived"
    );
}

#[test]
fn a_review_subject_an_inbox_item_still_points_at_is_never_let_go_of() {
    let mut attention = engine();
    // One turn, whose item says it is waiting to be reviewed, and then enough separately captured
    // change sets to take the subject table past its bound.
    attention
        .apply(&turn_completed(1, 1_000, 1), reading(0))
        .expect("the store records the decision");
    for index in 0..MANY_SUBJECTS {
        let sequence = u64::try_from(index).expect("a small index") + 2;
        attention
            .apply(
                &event(
                    AttentionSource::Semantic,
                    sequence,
                    2_000 + sequence,
                    EventKind::ChangeSetCaptured {
                        session_id: session(1),
                        change_set_id: ChangeSetId::new(Uuid::from_bytes([
                            u8::try_from(index % 251).expect("a byte"),
                            u8::try_from(index / 251).expect("a byte"),
                            0,
                            0,
                            0,
                            0,
                            0,
                            0,
                            0,
                            0,
                            0,
                            0,
                            0,
                            0,
                            0,
                            9,
                        ])),
                        version: 1,
                        summary: "captured the workspace".to_owned(),
                    },
                ),
                reading(0),
            )
            .expect("the store records the decision");
    }
    let state = attention
        .reviews()
        .expect("the store is this owner's")
        .state(&actor("local:501"), &turn_subject())
        .expect("the turn the inbox still points at is still a subject");
    assert!(state.outstanding);
    attention
        .review_as(&actor("local:501"), &turn_subject(), 1, reading(1_000))
        .expect("and the review it says is waiting can be completed");
}

fn change_set_events(count: usize, from: u64) -> Vec<SourceEvent> {
    (0..count)
        .map(|index| {
            let sequence = u64::try_from(index).expect("a small index") + from;
            event(
                AttentionSource::Semantic,
                sequence,
                2_000 + sequence,
                EventKind::ChangeSetCaptured {
                    session_id: session(1),
                    change_set_id: ChangeSetId::new(Uuid::from_bytes([
                        u8::try_from(index % 251).expect("a byte"),
                        u8::try_from(index / 251).expect("a byte"),
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        0,
                        9,
                    ])),
                    version: 1,
                    summary: "captured the workspace".to_owned(),
                },
            )
        })
        .collect()
}

#[test]
fn a_turn_whose_name_a_key_cannot_carry_is_protected_like_any_other() {
    // A turn identifier that carries the key's own separator, and one long enough that the key is
    // a digest of it rather than the name itself.
    for name in ["part|two", &"t".repeat(200)] {
        let mut attention = engine();
        let turn_id = AgentTurnId::new(name).expect("an identifier");
        attention
            .apply(
                &event(
                    AttentionSource::Semantic,
                    1,
                    1_000,
                    EventKind::TurnCompleted {
                        session_id: session(1),
                        turn_id: turn_id.clone(),
                        version: 1,
                        change_set: None,
                        summary: "rewrote the parser".to_owned(),
                    },
                ),
                reading(0),
            )
            .expect("the store records the decision");
        for source in change_set_events(MANY_SUBJECTS, 2) {
            attention
                .apply(&source, reading(0))
                .expect("the store records the decision");
        }
        let subject = ReviewSubject::CompletedTurn {
            session_id: session(1),
            turn_id,
        };
        assert!(
            attention
                .reviews()
                .expect("the store is this owner's")
                .state(&actor("local:501"), &subject)
                .is_some(),
            "{name:?} is still a subject the inbox points at"
        );
    }
}

#[test]
fn a_subject_an_actor_has_acknowledged_is_never_let_go_of() {
    let mut attention = engine();
    let early = ChangeSetId::new(Uuid::from_bytes([200; 16]));
    attention
        .apply(
            &event(
                AttentionSource::Semantic,
                1,
                1_000,
                EventKind::ChangeSetCaptured {
                    session_id: session(1),
                    change_set_id: early,
                    version: 1,
                    summary: "captured the workspace".to_owned(),
                },
            ),
            reading(0),
        )
        .expect("the store records the decision");
    let subject = ReviewSubject::ChangeSet {
        session_id: session(1),
        change_set_id: early,
    };
    attention
        .review_as(&actor("local:501"), &subject, 1, reading(1_000))
        .expect("the version is one the host holds");

    for source in change_set_events(MANY_SUBJECTS, 2) {
        attention
            .apply(&source, reading(0))
            .expect("the store records the decision");
    }
    let state = attention
        .reviews()
        .expect("the store is this owner's")
        .state(&actor("local:501"), &subject)
        .expect("what an actor read is still there to be read back");
    assert_eq!(state.acknowledged_version, Nullable::some(U64::new(1)));
}

#[test]
fn one_more_actor_than_the_store_admits_is_refused_rather_than_displacing_one() {
    let mut attention = engine();
    attention
        .apply(&approval(1, 1_000, "req-1"), reading(0))
        .expect("the store records the decision");
    let key = key(
        &attention,
        AttentionRule::PendingApproval,
        &approval_subject("req-1"),
    );
    for index in 0..MAX_RETAINED_ACTORS {
        attention
            .acknowledge_keys(
                &actor(&format!("device:{index}")),
                std::slice::from_ref(&key),
                reading(1_000),
            )
            .expect("the store admits it");
    }
    let refused = attention.acknowledge_keys(
        &actor("device:one-too-many"),
        std::slice::from_ref(&key),
        reading(1_000),
    );
    assert!(refused.is_err(), "a new actor past the bound is refused");
    assert_eq!(
        attention
            .revision(&actor("device:0"))
            .expect("the store is this owner's"),
        1,
        "and nothing an actor already here recorded was deleted to make room"
    );
    attention
        .acknowledge_keys(
            &actor("device:0"),
            std::slice::from_ref(&key),
            reading(2_000),
        )
        .expect("an actor already here is always admitted");
}

#[test]
fn a_page_that_continues_after_a_key_the_inbox_no_longer_holds_is_refused() {
    let mut attention = engine();
    attention
        .apply(&approval(1, 1_000, "req-1"), reading(0))
        .expect("the store records the decision");
    let gone = key(
        &attention,
        AttentionRule::PendingApproval,
        &approval_subject("req-gone"),
    );
    let refused = attention.read_as(
        &actor("local:501"),
        &AttentionReadParams {
            after: Nullable::some(gone),
            ..page()
        },
        reading(0),
        Content::Whole,
    );
    assert!(
        refused.is_err(),
        "starting again at the beginning would repeat what the client already has"
    );
}

// ----- The inbox read ----------------------------------------------------------------------

#[test]
fn the_inbox_read_carries_the_escalation_the_quiet_window_and_the_gaps_together() {
    let mut attention = engine();
    attention
        .set_quiet_hours(Some(quiet_over_noon()))
        .expect("the store records the window");
    attention
        .apply(&approval(1, 1_000, "req-1"), reading(0))
        .expect("the store records the decision");
    attention
        .apply(&approval(9, 9_000, "req-9"), reading(1_000))
        .expect("the store records the decision");
    let read = attention
        .read_as(&actor("local:501"), &page(), reading(1_000), Content::Whole)
        .expect("the page is served");
    assert_eq!(read.items.len(), 2);
    assert!(read.quiet_now);
    assert!(read.quiet_hours_provable);
    assert_eq!(read.gaps.len(), 1);
    assert!(
        read.items
            .iter()
            .all(|item| item.level == AttentionLevel::Urgent),
        "an urgent pending approval stays in the inbox during quiet hours"
    );
    assert!(
        read.items
            .iter()
            .all(|item| item.notification == NotificationState::Deferred),
        "what quiet hours suppress is the audible delivery, not the item"
    );
}

// ----- What a key carries ---------------------------------------------------------------------

#[test]
fn a_key_carries_none_of_the_text_the_condition_came_from() {
    // A key reaches every caller that may read the inbox at all, including one the host cannot
    // narrow retained content to. So the text a condition came from cannot travel inside it.
    let mut attention = engine();
    let secret = "deploying with token hunter2";
    for source in [
        command(1, 1_000, secret, 101),
        notice(1, 2_000, secret, false),
    ] {
        attention
            .apply(&source, reading(0))
            .expect("the store records the decision");
    }
    let items = whole_inbox(&attention);
    let keys: Vec<_> = items.iter().map(|item| item.key.clone()).collect();
    assert_eq!(keys.len(), 2);
    for key in &keys {
        assert!(
            !key.as_str().contains("hunter2") && !key.as_str().contains("deploying"),
            "the subject does not travel inside its key: {key}"
        );
        let derived = key
            .as_str()
            .split_once('|')
            .expect("a key names its rule")
            .1;
        assert!(derived.starts_with(DERIVED_MARKER));
    }
    // And a caller the host cannot narrow gets neither the text nor a key carrying it.
    let narrowed = attention
        .inbox_as(&actor("device:phone"), true, Content::Narrowed)
        .expect("the store is this owner's");
    assert!(narrowed.iter().all(|item| item.summary.0.is_none()));
    assert!(
        narrowed
            .iter()
            .all(|item| !item.key.as_str().contains("hunter2"))
    );
    // The derivation is still the engine's own, so acknowledging by the key it gave works.
    let command_key = items
        .iter()
        .find(|item| item.rule == AttentionRule::CommandFailed)
        .expect("the command is in the inbox")
        .key
        .clone();
    assert_eq!(
        command_key,
        key(
            &attention,
            AttentionRule::CommandFailed,
            &Subject::command(session(1), secret)
        )
    );
}

// ----- Announcement identity ------------------------------------------------------------------

#[test]
fn an_announcement_identity_is_never_given_out_twice() {
    // A condition that ends and comes back is a new item, and its first announcement is not the
    // one a consumer recorded before. Settling the old identity must not settle the new decision.
    let mut attention = engine();
    let lost = |sequence: u64, at_ms: u64| {
        event(
            AttentionSource::Semantic,
            sequence,
            at_ms,
            EventKind::HostContactLost {
                detail: "the relay closed".to_owned(),
            },
        )
    };
    attention
        .apply(&lost(1, 1_000), reading(0))
        .expect("the store records the decision");
    let first = attention
        .take_announcements(&|_| true)
        .expect("the store is this owner's");
    assert_eq!(first.len(), 1);
    attention
        .apply(
            &event(
                AttentionSource::Semantic,
                2,
                2_000,
                EventKind::HostContactRestored,
            ),
            reading(1_000),
        )
        .expect("the store records the decision");
    assert_eq!(
        attention
            .awaiting_delivery()
            .expect("the store is this owner's"),
        0,
        "the condition ended"
    );
    attention
        .apply(&lost(3, 3_000), reading(2_000))
        .expect("the store records the decision");
    let second = attention
        .take_announcements(&|_| true)
        .expect("the store is this owner's");
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].key, first[0].key, "the same condition");
    assert_ne!(
        second[0].number, first[0].number,
        "but not the same decision"
    );

    // The consumer that recorded the first one settles it late. The second is still outstanding.
    attention
        .settle_announcements(&[(first[0].key.clone(), first[0].number)])
        .expect("the store records the settlement");
    assert_eq!(
        attention
            .awaiting_delivery()
            .expect("the store is this owner's"),
        1,
        "an identity from before the condition returned settles nothing after it"
    );
    attention
        .settle_announcements(&[(second[0].key.clone(), second[0].number)])
        .expect("the store records the settlement");
    assert_eq!(
        attention
            .awaiting_delivery()
            .expect("the store is this owner's"),
        0
    );
}

#[test]
fn an_announcement_identity_keeps_going_forward_across_a_restart() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    let taken;
    {
        let mut attention =
            Attention::open(&path, reading(0), &opener()).expect("the feature store opens");
        attention
            .apply(&command(1, 1_000, "cargo test", 101), reading(0))
            .expect("the store records the decision");
        taken = attention
            .take_announcements(&|_| true)
            .expect("the store is this owner's");
        assert_eq!(taken.len(), 1);
    }
    let mut reopened =
        Attention::open(&path, reading(10_000), &opener()).expect("the feature store reopens");
    reopened
        .apply(&notice(1, 2_000, "build finished", false), reading(10_000))
        .expect("the store records the decision");
    let after = reopened
        .take_announcements(&|_| true)
        .expect("the store is this owner's");
    let fresh = after
        .iter()
        .find(|one| one.rule == AttentionRule::ApplicationNotice)
        .expect("the notice decided an announcement");
    assert_ne!(
        fresh.number, taken[0].number,
        "no identity this store has given out comes back after a restart"
    );
}

// ----- What the bound may never let go of -----------------------------------------------------

#[test]
fn a_decision_no_consumer_has_settled_is_never_let_go_of() {
    // A notice is the most droppable thing in the set. One with an announcement nobody has taken
    // is still the only record of that decision, so the bound holds it rather than losing it.
    let mut attention = engine();
    attention
        .apply(&notice(1, 1_000, "the first notice", false), reading(0))
        .expect("the store records the decision");
    let held = notice_key(&attention, "the first notice");
    assert_eq!(
        attention
            .awaiting_delivery()
            .expect("the store is this owner's"),
        1
    );
    let bound = MAX_RETAINED_ATTENTION_ITEMS;
    for sequence in 2..=bound + 10 {
        attention
            .apply(
                &notice(
                    sequence,
                    1_000 + sequence,
                    &format!("notice {sequence}"),
                    false,
                ),
                reading(sequence * 60_001),
            )
            .expect("the store records the decision");
        // Everything after the first is taken and settled at once, so only the first is held.
        let taken = attention
            .take_announcements(&|_| true)
            .expect("the store is this owner's");
        let settled: Vec<_> = taken
            .iter()
            .filter(|one| one.key != held)
            .map(|one| (one.key.clone(), one.number))
            .collect();
        attention
            .settle_announcements(&settled)
            .expect("the store records the settlements");
    }
    assert!(
        whole_inbox(&attention).iter().any(|item| item.key == held),
        "the item whose decision nobody has taken is still there"
    );
    assert_eq!(
        attention
            .awaiting_delivery()
            .expect("the store is this owner's"),
        1
    );
}

#[test]
fn a_decision_quiet_hours_are_holding_is_never_let_go_of() {
    let mut attention = engine();
    attention
        .set_quiet_hours(Some(quiet_over_noon()))
        .expect("the store records the window");
    attention
        .apply(&notice(1, 1_000, "the first notice", false), reading(0))
        .expect("the store records the decision");
    let held = notice_key(&attention, "the first notice");
    assert!(
        whole_inbox(&attention)
            .iter()
            .any(|item| item.key == held && item.notification == NotificationState::Deferred),
        "the window is holding its announcement"
    );
    let bound = MAX_RETAINED_ATTENTION_ITEMS;
    for sequence in 2..=bound + 10 {
        attention
            .apply(
                &command(
                    sequence,
                    1_000 + sequence,
                    &format!("cargo test {sequence}"),
                    101,
                ),
                reading(sequence * 60_001),
            )
            .expect("the store records the decision");
    }
    assert!(
        whole_inbox(&attention).iter().any(|item| item.key == held),
        "a held announcement is work in flight, not a record of one"
    );
}

// ----- Review work the host has just been told about ------------------------------------------

#[test]
fn review_work_the_host_has_just_recorded_is_never_the_one_the_bound_lets_go_of() {
    // Every older subject has been read, so none of them may be let go of. The new capture is the
    // only unprotected one, and answering a capture by deleting it would lose review work outright.
    let mut attention = engine();
    let who = actor("local:501");
    let captured = |sequence: u64, byte: u8, version: u64| {
        event(
            AttentionSource::Semantic,
            sequence,
            1_000 + sequence,
            EventKind::ChangeSetCaptured {
                session_id: session(1),
                change_set_id: ChangeSetId::new(Uuid::from_bytes([byte; 16])),
                version,
                summary: "rewrote the parser".to_owned(),
            },
        )
    };
    let bound = u64::try_from(MANY_SUBJECTS).expect("a small bound");
    for sequence in 1..=bound {
        let mut bytes = [0u8; 16];
        bytes[..8].copy_from_slice(&sequence.to_be_bytes());
        let change_set_id = ChangeSetId::new(Uuid::from_bytes(bytes));
        attention
            .apply(
                &event(
                    AttentionSource::Semantic,
                    sequence,
                    1_000 + sequence,
                    EventKind::ChangeSetCaptured {
                        session_id: session(1),
                        change_set_id,
                        version: 1,
                        summary: "rewrote the parser".to_owned(),
                    },
                ),
                reading(sequence),
            )
            .expect("the store records the decision");
        attention
            .review_as(
                &who,
                &ReviewSubject::ChangeSet {
                    session_id: session(1),
                    change_set_id,
                },
                1,
                reading(sequence),
            )
            .expect("the actor reads it");
    }
    attention
        .apply(&captured(bound + 1, 0xee, 3), reading(bound + 1))
        .expect("the store records the decision");
    let fresh = ReviewSubject::ChangeSet {
        session_id: session(1),
        change_set_id: ChangeSetId::new(Uuid::from_bytes([0xee; 16])),
    };
    let state = attention
        .reviews()
        .expect("the store is this owner's")
        .state(&who, &fresh)
        .expect("the capture the host was just told about is review work it holds");
    assert_eq!(state.current_version, U64::new(3));
    assert!(state.outstanding);
}

#[test]
fn a_review_read_is_one_bounded_page_that_continues_where_the_last_one_ended() {
    let mut attention = engine();
    let who = actor("local:501");
    let total = MAX_REVIEW_SUBJECTS + 5;
    for sequence in 1..=total {
        let mut bytes = [0u8; 16];
        bytes[..8].copy_from_slice(&sequence.to_be_bytes());
        attention
            .apply(
                &event(
                    AttentionSource::Semantic,
                    sequence,
                    1_000 + sequence,
                    EventKind::ChangeSetCaptured {
                        session_id: session(1),
                        change_set_id: ChangeSetId::new(Uuid::from_bytes(bytes)),
                        version: 1,
                        summary: "rewrote the parser".to_owned(),
                    },
                ),
                reading(sequence),
            )
            .expect("the store records the decision");
    }
    let (first, more) = attention
        .reviews_as(&who, session(1), None, MAX_REVIEW_SUBJECTS * 4)
        .expect("a page from the oldest");
    assert_eq!(
        first.len(),
        usize::try_from(MAX_REVIEW_SUBJECTS).expect("a small bound"),
        "a caller cannot ask for more than the page bound"
    );
    assert!(more, "and it says there is more");
    let last = first.last().expect("a page").subject.clone();
    let (second, more) = attention
        .reviews_as(&who, session(1), Some(&last), MAX_REVIEW_SUBJECTS)
        .expect("a page that continues");
    assert_eq!(second.len(), 5);
    assert!(!more, "that is the end of the list");
    assert!(
        second.iter().all(|state| !first.contains(state)),
        "the second page is what the first did not carry"
    );

    // A continuation this session no longer holds is refused rather than restarting the list.
    let unknown = ReviewSubject::ChangeSet {
        session_id: session(1),
        change_set_id: ChangeSetId::new(Uuid::from_bytes([0xfe; 16])),
    };
    assert!(matches!(
        attention.reviews_as(&who, session(1), Some(&unknown), MAX_REVIEW_SUBJECTS),
        Err(kr_attention::Error::UnknownContinuation { .. })
    ));
}

// ----- What a resolution still knows ----------------------------------------------------------

#[test]
fn a_question_answered_after_its_reminder_record_left_is_still_a_change() {
    // The reminder record is a working set with a bound. The answer is a change since somebody's
    // last visit whether or not that record is still there, so the resolution carries its session.
    let mut attention = engine();
    let bound = MAX_RETAINED_PENDING_INPUTS;
    let first = nth_question(1);
    for index in 1..=bound {
        let sequence = u64::try_from(index).expect("a small index");
        attention
            .apply(
                &pending_question(sequence, sequence, nth_question(index), true, sequence),
                reading(sequence),
            )
            .expect("the store records the decision");
    }
    // Every reminder has been raised, so the oldest record is one the bound may take.
    attention
        .tick_all(reading(IDLE_REMINDER_MS * 2))
        .expect("the store records the decisions");
    let sequence = u64::try_from(bound).expect("a small bound") + 1;
    attention
        .apply(
            &pending_question(sequence, sequence, nth_question(bound + 1), true, sequence),
            reading(IDLE_REMINDER_MS * 2),
        )
        .expect("the store records the decision");
    assert!(
        !attention
            .engine()
            .expect("the store is this owner's")
            .pending_inputs()
            .contains_key(&first),
        "the oldest reminded record is the one the bound took"
    );
    assert!(
        attention
            .engine()
            .expect("the store is this owner's")
            .pending_inputs()
            .len()
            <= bound,
        "the bound held"
    );
    let before = attention
        .changed_as(&actor("local:501"), 500, 0, Content::Whole)
        .expect("the store is this owner's")
        .changes
        .len();
    attention
        .apply(
            &event(
                AttentionSource::Questions,
                sequence + 1,
                sequence + 1,
                EventKind::QuestionResolved {
                    question_id: first,
                    session_id: session(1),
                    answered: true,
                },
            ),
            reading(IDLE_REMINDER_MS * 3),
        )
        .expect("the store records the decision");
    let after = attention
        .changed_as(&actor("local:501"), 500, 0, Content::Whole)
        .expect("the store is this owner's");
    assert_eq!(
        after.changes.len(),
        before + 1,
        "the answer is a change since a visit whatever the reminder record holds"
    );
    assert!(
        after
            .changes
            .iter()
            .any(|change| change.kind
                == kr_protocol::attention::SemanticChangeKind::QuestionAnswered)
    );
}

// ----- What the bound may never let go of, continued ------------------------------------------

#[test]
fn a_condition_nobody_has_decided_about_yet_is_never_let_go_of() {
    // The bound is enforced as an item is raised, before anything has been decided about it. An
    // item that is the only droppable thing there is must still survive that, or the newest
    // condition is the one the inbox always loses.
    let mut attention = engine();
    let bound = MAX_RETAINED_ATTENTION_ITEMS;
    for sequence in 1..=bound {
        attention
            .apply(
                &notice(
                    sequence,
                    1_000 + sequence,
                    &format!("notice {sequence}"),
                    false,
                ),
                reading(sequence * 60_001),
            )
            .expect("the store records the decision");
    }
    // Nothing has been settled, so every item there is protected already.
    assert_eq!(
        attention
            .awaiting_delivery()
            .expect("the store is this owner's"),
        usize::try_from(bound).expect("a small bound")
    );
    let newest = notice_key(&attention, "the newest notice");
    attention
        .apply(
            &notice(bound + 1, 2_000 + bound, "the newest notice", false),
            reading((bound + 1) * 60_001),
        )
        .expect("the store records the decision");
    assert!(
        whole_inbox(&attention)
            .iter()
            .any(|item| item.key == newest),
        "the condition that has just arrived is not the one the bound takes"
    );

    // The same holds on the replay path, where nothing is decided until the tick.
    let mut rebuilt = engine();
    let events: Vec<_> = (1..=bound + 1)
        .map(|sequence| {
            notice(
                sequence,
                1_000 + sequence,
                &format!("replayed {sequence}"),
                false,
            )
        })
        .collect();
    rebuilt
        .rebuild(&events, reading(0))
        .expect("the store records the rebuild");
    assert_eq!(
        whole_inbox(&rebuilt).len(),
        usize::try_from(bound).expect("a small bound") + 1,
        "a rebuild decides nothing, so it lets go of nothing"
    );
}

// ----- Review work is not retention's to take -------------------------------------------------

#[test]
fn review_work_survives_every_event_that_follows_it() {
    // Protection that lasted only for the event that recorded a subject would be no protection:
    // the next record of any kind would take it away before a client could read it.
    let mut attention = engine();
    let who = actor("local:501");
    for index in 1..=MANY_SUBJECTS {
        let mut bytes = [0u8; 16];
        bytes[..8].copy_from_slice(&u64::try_from(index).expect("a small index").to_be_bytes());
        let change_set_id = ChangeSetId::new(Uuid::from_bytes(bytes));
        let sequence = u64::try_from(index).expect("a small index");
        attention
            .apply(
                &event(
                    AttentionSource::Semantic,
                    sequence,
                    1_000 + sequence,
                    EventKind::ChangeSetCaptured {
                        session_id: session(1),
                        change_set_id,
                        version: 1,
                        summary: "rewrote the parser".to_owned(),
                    },
                ),
                reading(sequence),
            )
            .expect("the store records the decision");
        attention
            .review_as(
                &who,
                &ReviewSubject::ChangeSet {
                    session_id: session(1),
                    change_set_id,
                },
                1,
                reading(sequence),
            )
            .expect("the actor reads it");
    }
    let fresh = ChangeSetId::new(Uuid::from_bytes([0xee; 16]));
    let sequence = u64::try_from(MANY_SUBJECTS).expect("a small bound") + 1;
    attention
        .apply(
            &event(
                AttentionSource::Semantic,
                sequence,
                2_000 + sequence,
                EventKind::ChangeSetCaptured {
                    session_id: session(1),
                    change_set_id: fresh,
                    version: 3,
                    summary: "rewrote the parser".to_owned(),
                },
            ),
            reading(sequence),
        )
        .expect("the store records the decision");
    // Any event at all, of any kind, that follows the capture.
    attention
        .apply(
            &event(
                AttentionSource::Semantic,
                sequence + 1,
                2_000 + sequence,
                EventKind::Observed,
            ),
            reading(sequence + 1),
        )
        .expect("the store records the decision");
    let subject = ReviewSubject::ChangeSet {
        session_id: session(1),
        change_set_id: fresh,
    };
    let state = attention
        .reviews()
        .expect("the store is this owner's")
        .state(&who, &subject)
        .expect("review work the host was told about is review work it still holds");
    assert_eq!(state.current_version, U64::new(3));
    assert!(state.outstanding);
    attention
        .review_as(&who, &subject, 3, reading(sequence + 2))
        .expect("and it can still be acknowledged");
}

#[test]
fn a_new_version_does_not_move_a_subject_under_a_page_that_is_continuing() {
    // A page continues by the order the host first heard of a subject. Continuing by the recorded
    // moment would skip a subject that moved behind the continuation and repeat one that moved
    // ahead of it.
    let mut attention = engine();
    let who = actor("local:501");
    let first = ChangeSetId::new(Uuid::from_bytes([1; 16]));
    let second = ChangeSetId::new(Uuid::from_bytes([2; 16]));
    let captured = |sequence: u64, at_ms: u64, id: ChangeSetId, version: u64| {
        event(
            AttentionSource::Semantic,
            sequence,
            at_ms,
            EventKind::ChangeSetCaptured {
                session_id: session(1),
                change_set_id: id,
                version,
                summary: "rewrote the parser".to_owned(),
            },
        )
    };
    for source in [captured(1, 1_000, first, 1), captured(2, 2_000, second, 1)] {
        attention
            .apply(&source, reading(0))
            .expect("the store records the decision");
    }
    let (page, more) = attention
        .reviews_as(&who, session(1), None, 1)
        .expect("a page from the oldest");
    assert_eq!(page.len(), 1);
    assert!(more);
    let after = page[0].subject.clone();

    // The subject the client was just given moves to the newest recorded moment.
    attention
        .apply(&captured(3, 3_000, first, 2), reading(0))
        .expect("the store records the decision");
    let (next, more) = attention
        .reviews_as(&who, session(1), Some(&after), MAX_REVIEW_SUBJECTS)
        .expect("a page that continues");
    assert!(!more);
    assert_eq!(
        next.len(),
        1,
        "the subject behind the continuation is still served: {next:?}"
    );
    assert!(matches!(
        next[0].subject,
        ReviewSubject::ChangeSet { change_set_id, .. } if change_set_id == second
    ));
}

// ----- What retention may not take from a decision --------------------------------------------

#[test]
fn a_settled_decision_is_kept_until_its_window_has_run() {
    // The item is the whole of what the engine remembers a de-duplication window by. Letting go of
    // one inside its window would announce the same condition twice in under a minute.
    let mut attention = engine();
    let bound = MAX_RETAINED_ATTENTION_ITEMS;
    let first = notice_key(&attention, "the first notice");
    for sequence in 1..=bound + 1 {
        attention
            .apply(
                &notice(sequence, sequence, &notice_body(sequence), false),
                reading(1_000),
            )
            .expect("the store records the decision");
    }
    // Every decision has been recorded by a consumer, so nothing is waiting on delivery.
    deliver(&mut attention);
    let inside = attention
        .tick_all(reading(2_000))
        .expect("the store records the decision");
    assert!(
        !inside
            .iter()
            .any(|outcome| matches!(outcome, Outcome::Dropped { .. })),
        "nothing is let go of inside its own window: {inside:?}"
    );
    assert!(whole_inbox(&attention).iter().any(|item| item.key == first));

    // Past the window it is a record of a condition, and the bound may have it.
    let outside = attention
        .tick_all(reading(DEDUPLICATION_WINDOW_MS + 2_000))
        .expect("the store records the decision");
    assert!(
        outside
            .iter()
            .any(|outcome| matches!(outcome, Outcome::Dropped { .. })),
        "and past it the bound bites: {outside:?}"
    );
}

// ----- A record arriving late -----------------------------------------------------------------

#[test]
fn a_turn_version_the_host_already_holds_reopens_no_review_and_announces_nothing() {
    let mut attention = engine();
    let who = actor("local:501");
    attention
        .apply(&turn_completed(1, 1_000, 2), reading(0))
        .expect("the store records the decision");
    let subject = ReviewSubject::CompletedTurn {
        session_id: session(1),
        turn_id: AgentTurnId::new("turn-1").expect("an identifier"),
    };
    attention
        .review_as(&who, &subject, 2, reading(1_000))
        .expect("the actor reads it");
    assert!(
        attention
            .inbox_as(&who, false, Content::Whole)
            .expect("the store is this owner's")
            .is_empty(),
        "the review is complete, so nothing is waiting for this actor"
    );
    let before = attention
        .changed_as(&who, 500, 0, Content::Whole)
        .expect("the store is this owner's")
        .changes
        .len();

    // The same turn at a version the host has already passed, arriving late under its own cursor.
    let outcomes = attention
        .apply(&turn_completed(2, 2_000, 1), reading(2_000))
        .expect("the store records the decision");
    assert!(
        raised(&outcomes).is_empty() && notified(&outcomes).is_empty(),
        "a record the host already holds is consumed and nothing else: {outcomes:?}"
    );
    assert!(
        attention
            .inbox_as(&who, false, Content::Whole)
            .expect("the store is this owner's")
            .is_empty(),
        "and the completed review stays complete"
    );
    assert_eq!(
        attention
            .changed_as(&who, 500, 0, Content::Whole)
            .expect("the store is this owner's")
            .changes
            .len(),
        before,
        "a version nobody moved is not a change since a visit"
    );
    let state = attention
        .reviews()
        .expect("the store is this owner's")
        .state(&who, &subject)
        .expect("the subject is still there");
    assert_eq!(state.current_version, U64::new(2));
    assert!(!state.outstanding);
    // And it was consumed: the next event is not read as a range retention took.
    assert_eq!(
        attention
            .engine()
            .expect("the store is this owner's")
            .consumed(one(), AttentionSource::Semantic),
        Some(2)
    );
}

#[test]
fn a_subject_recorded_after_a_reopen_takes_the_next_place_in_the_page() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    let captured = |sequence: u64, byte: u8| {
        event(
            AttentionSource::Semantic,
            sequence,
            1_000 + sequence,
            EventKind::ChangeSetCaptured {
                session_id: session(1),
                change_set_id: ChangeSetId::new(Uuid::from_bytes([byte; 16])),
                version: 1,
                summary: "rewrote the parser".to_owned(),
            },
        )
    };
    {
        let mut attention =
            Attention::open(&path, reading(0), &opener()).expect("the feature store opens");
        attention
            .apply(&captured(1, 1), reading(0))
            .expect("the store records the decision");
    }
    let mut reopened =
        Attention::open(&path, reading(1_000), &opener()).expect("the feature store reopens");
    reopened
        .apply(&captured(2, 2), reading(1_000))
        .expect("the store records the decision");
    let (page, more) = reopened
        .reviews_as(&actor("local:501"), session(1), None, MAX_REVIEW_SUBJECTS)
        .expect("a page from the oldest");
    assert!(!more);
    let order: Vec<_> = page
        .iter()
        .map(|state| match &state.subject {
            ReviewSubject::ChangeSet { change_set_id, .. } => *change_set_id,
            ReviewSubject::CompletedTurn { .. } => panic!("a change set was recorded"),
        })
        .collect();
    assert_eq!(
        order,
        vec![
            ChangeSetId::new(Uuid::from_bytes([1; 16])),
            ChangeSetId::new(Uuid::from_bytes([2; 16]))
        ],
        "the one recorded after the reopen takes the place after it, not beside it"
    );
}

// ----- A record arriving late, continued ------------------------------------------------------

/// A turn and its change set at versions of their own, so a late one of each can be told apart.
fn turn_with_change_set(
    sequence: u64,
    at_ms: u64,
    turn_version: u64,
    change_set_version: u64,
) -> SourceEvent {
    event(
        AttentionSource::Semantic,
        sequence,
        at_ms,
        EventKind::TurnCompleted {
            session_id: session(1),
            turn_id: AgentTurnId::new("turn-1").expect("an identifier"),
            version: turn_version,
            change_set: Some((
                ChangeSetId::new(Uuid::from_bytes([5; 16])),
                change_set_version,
            )),
            summary: "rewrote the parser".to_owned(),
        },
    )
}

#[test]
fn a_late_turn_beside_a_newer_change_set_still_records_the_change_set() {
    // Each version an event names is weighed on its own. The turn is a record the host already
    // holds, so nothing about it moves; the change set is one it has not seen, so all of it does.
    for replay in [false, true] {
        let mut attention = engine();
        let who = actor("local:501");
        let first = turn_with_change_set(1, 1_000, 2, 1);
        let late = turn_with_change_set(2, 2_000, 1, 2);
        if replay {
            attention
                .rebuild(std::slice::from_ref(&first), reading(0))
                .expect("the store records the rebuild");
        } else {
            attention
                .apply(&first, reading(0))
                .expect("the store records the decision");
        }
        let change_set = ReviewSubject::ChangeSet {
            session_id: session(1),
            change_set_id: ChangeSetId::new(Uuid::from_bytes([5; 16])),
        };
        attention
            .review_as(&who, &change_set, 1, reading(1_000))
            .expect("the actor reads it");
        let before = attention
            .changed_as(&who, 500, 0, Content::Whole)
            .expect("the store is this owner's")
            .changes
            .len();

        if replay {
            attention
                .rebuild(std::slice::from_ref(&late), reading(2_000))
                .expect("the store records the rebuild");
        } else {
            attention
                .apply(&late, reading(2_000))
                .expect("the store records the decision");
        }
        let state = attention
            .reviews()
            .expect("the store is this owner's")
            .state(&who, &change_set)
            .expect("the change set is a subject the host holds");
        assert_eq!(
            state.current_version,
            U64::new(2),
            "the change set the host had not seen moved, whatever the turn beside it said"
        );
        assert!(state.outstanding, "and it is review work again");
        assert_eq!(
            attention
                .changed_as(&who, 500, 0, Content::Whole)
                .expect("the store is this owner's")
                .changes
                .len(),
            before + 1,
            "the capture is one change since a visit, and the late turn is none"
        );
        let turn = attention
            .reviews()
            .expect("the store is this owner's")
            .state(
                &who,
                &ReviewSubject::CompletedTurn {
                    session_id: session(1),
                    turn_id: AgentTurnId::new("turn-1").expect("an identifier"),
                },
            )
            .expect("the turn is still a subject");
        assert_eq!(
            turn.current_version,
            U64::new(2),
            "and the turn did not move"
        );
    }
}

// ----- What a clock nobody could prove may not anchor -----------------------------------------

#[test]
fn an_announcement_stamped_on_an_unprovable_clock_is_not_measured_against_a_proved_one() {
    // The two readings are not on the same scale. Subtracting one from the other could make a
    // two-second-old announcement look an hour old, and the same condition would be announced
    // again inside its own de-duplication window.
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    {
        let mut attention =
            Attention::open(&path, HostReading::new(boot(), 0, 1_000, false), &opener())
                .expect("the feature store opens");
        attention
            .apply(
                &notice(1, 1_000, "build finished", false),
                HostReading::new(boot(), 10_000, 1_000, false),
            )
            .expect("the store records the decision");
        assert_eq!(
            attention
                .awaiting_delivery()
                .expect("the store is this owner's"),
            1,
            "it went out at once"
        );
    }
    // Two seconds later on the machine's own clock, with the wall clock corrected and proved.
    let mut reopened = Attention::open(
        &path,
        HostReading::new(boot(), 12_000, NOON, true),
        &opener(),
    )
    .expect("the feature store reopens");
    let outcomes = reopened
        .tick_all(HostReading::new(boot(), 12_000, NOON, true))
        .expect("the store records the decision");
    assert!(
        notified(&outcomes).is_empty(),
        "an interval the host cannot measure starts again rather than reading as an hour: \
         {outcomes:?}"
    );
    let repeated = reopened
        .apply(
            &notice(2, 2_000, "build finished", false),
            HostReading::new(boot(), 12_500, NOON + 500, true),
        )
        .expect("the store records the decision");
    assert!(
        notified(&repeated).is_empty(),
        "and the same condition inside the window is counted rather than announced: {repeated:?}"
    );
}

// ----- What a clock nobody could prove may not anchor, continued ------------------------------

#[test]
fn a_request_stamped_on_an_unprovable_clock_does_not_come_back_five_minutes_old() {
    // The reminder is measured from the moment the request became pending. A host that could not
    // prove its clock then cannot measure against that moment once it can: the wait starts again,
    // which raises the reminder late rather than the instant the session comes back.
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    {
        let mut attention =
            Attention::open(&path, HostReading::new(boot(), 0, 1_000, false), &opener())
                .expect("the feature store opens");
        attention
            .apply(
                &event(
                    AttentionSource::Questions,
                    1,
                    0,
                    EventKind::QuestionPending {
                        question_id: question(9),
                        session_id: session(1),
                        verified: true,
                        pending_since_ms: TimestampMs::new(1_000),
                        // No anchor at all, which is what every producer in this build gives.
                        pending_since_anchor: None,
                        summary: "which branch?".to_owned(),
                    },
                ),
                HostReading::new(boot(), 10_000, 1_000, false),
            )
            .expect("the store records the decision");
    }
    // Two seconds of the machine's own clock later, with the wall clock corrected an hour ahead.
    let mut reopened = Attention::open(
        &path,
        HostReading::new(boot(), 12_000, 3_603_000, true),
        &opener(),
    )
    .expect("the feature store reopens");
    let decided = reopened
        .tick_all(HostReading::new(boot(), 12_000, 3_603_000, true))
        .expect("the store records the decision");
    assert!(
        !raised(&decided).contains(&AttentionRule::InputIdleReminder),
        "two seconds is not five minutes, whatever subtracting one clock from the other says: \
         {decided:?}"
    );
    // And the reminder is still owed, at five minutes from where the wait started again.
    let late = reopened
        .tick_all(HostReading::new(
            boot(),
            12_000 + IDLE_REMINDER_MS + 1,
            3_603_000,
            true,
        ))
        .expect("the store records the decision");
    assert!(
        raised(&late).contains(&AttentionRule::InputIdleReminder),
        "the reminder is late rather than lost: {late:?}"
    );
}

#[test]
fn an_escalation_stamped_on_an_unprovable_clock_does_not_come_back_urgent() {
    // The moments are all noon-relative, so the wrong arithmetic would give an hour rather than a
    // negative number that clamps to nought and passes for the wrong reason.
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    {
        let mut attention =
            Attention::open(&path, HostReading::new(boot(), 0, NOON, false), &opener())
                .expect("the feature store opens");
        attention
            .apply(
                &adapter_failed(1, 0),
                HostReading::new(boot(), 10_000, NOON, false),
            )
            .expect("the store records the decision");
        assert_eq!(whole_inbox(&attention)[0].level, AttentionLevel::Notable);
    }
    let later = NOON + 3_602_000;
    let mut reopened = Attention::open(
        &path,
        HostReading::new(boot(), 12_000, later, true),
        &opener(),
    )
    .expect("the store reopens");
    reopened
        .tick_all(HostReading::new(boot(), 12_000, later, true))
        .expect("the store records the decision");
    assert_eq!(
        whole_inbox(&reopened)[0].level,
        AttentionLevel::Notable,
        "an adapter that failed two seconds ago has not been down for five minutes"
    );
    // And the escalation is late rather than lost.
    reopened
        .tick_all(HostReading::new(
            boot(),
            12_000 + ADAPTER_ESCALATION_MS + 1,
            later,
            true,
        ))
        .expect("the store records the decision");
    assert_eq!(whole_inbox(&reopened)[0].level, AttentionLevel::Urgent);
}

#[test]
fn a_moment_with_no_anchor_starts_its_interval_where_the_host_read_the_record() {
    // The record says when the request became pending on a wall clock, and nothing about where
    // that moment sat on a clock an interval can be measured on. So the wait starts where the host
    // read the record: late by however long the record waited, rather than an hour old because a
    // wall clock moved.
    let mut attention = engine();
    attention
        .apply(
            &event(
                AttentionSource::Questions,
                1,
                0,
                EventKind::QuestionPending {
                    question_id: question(9),
                    session_id: session(1),
                    verified: true,
                    pending_since_ms: TimestampMs::new(NOON),
                    pending_since_anchor: None,
                    summary: "which branch?".to_owned(),
                },
            ),
            HostReading::new(boot(), 12_000, NOON + 3_602_000, true),
        )
        .expect("the store records the decision");
    let decided = attention
        .tick_all(HostReading::new(boot(), 12_000, NOON + 3_602_000, true))
        .expect("the store records the decision");
    assert!(
        !raised(&decided).contains(&AttentionRule::InputIdleReminder),
        "a wait with no anchor is not an hour old: {decided:?}"
    );

    // A producer that read the continuous clock when it recorded the moment passes that reading,
    // and the wait counts from there.
    let mut vouched = engine();
    vouched
        .apply(
            &SourceEvent::anchored(
                EventCursor::new(AttentionSource::Questions, 1),
                TimestampMs::new(NOON),
                kr_attention::time::Anchor::new(boot(), 0),
                EventKind::QuestionPending {
                    question_id: question(9),
                    session_id: session(1),
                    verified: true,
                    pending_since_ms: TimestampMs::new(NOON),
                    pending_since_anchor: Some(kr_attention::time::Anchor::new(boot(), 0)),
                    summary: "which branch?".to_owned(),
                },
            ),
            HostReading::new(boot(), IDLE_REMINDER_MS + 1, NOON + 3_602_000, true),
        )
        .expect("the store records the decision");
    let owed = vouched
        .tick_all(HostReading::new(
            boot(),
            IDLE_REMINDER_MS + 1,
            NOON + 3_602_000,
            true,
        ))
        .expect("the store records the decision");
    assert!(
        raised(&owed).contains(&AttentionRule::InputIdleReminder),
        "and a wait the producer anchored is measured from where it started: {owed:?}"
    );
}

#[test]
fn a_store_that_holds_state_and_has_lost_its_key_secret_is_refused() {
    // Every key in it was derived under a secret this build cannot reproduce, so a resolution
    // would look for an item under a name nothing there carries and the condition would stay
    // outstanding for ever. Refusing says so; serving it would not.
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    {
        let mut attention =
            Attention::open(&path, reading(0), &opener()).expect("the feature store opens");
        attention
            .apply(&approval(1, 1_000, "req-1"), reading(0))
            .expect("the store records the decision");
    }
    {
        let connection = rusqlite::Connection::open(&path).expect("the store is a database");
        connection
            .execute("DELETE FROM attention_key_secret", [])
            .expect("the row goes");
    }
    assert!(
        matches!(
            Attention::open(&path, reading(1_000), &opener()),
            Err(kr_attention::Error::StoreUnreadable { .. })
        ),
        "a store that lost the secret its keys were derived under is refused"
    );
}

// ----- What a restart may not do twice --------------------------------------------------------

#[test]
fn an_interval_restarted_by_a_reboot_is_not_restarted_again_by_the_next_reopen() {
    // The first restart is the honest answer to an anchor whose boot has ended. Leaving that dead
    // anchor written down would make every later reopen give the same answer, and an interval this
    // boot's clock can measure exactly would never run.
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    {
        let mut attention =
            Attention::open(&path, HostReading::new(boot(), 0, NOON, true), &opener())
                .expect("the feature store opens");
        attention
            .apply(
                &notice(1, 1_000, "build finished", false),
                HostReading::new(boot(), 10_000, NOON, true),
            )
            .expect("the store records the decision");
        deliver(&mut attention);
    }
    // A reboot. The interval starts again, which is right, and the new start is written down.
    {
        let after_reboot = HostReading::new(next_boot(), 1_000, NOON + 60_000, true);
        let mut reopened =
            Attention::open(&path, after_reboot, &opener()).expect("the store reopens");
        reopened
            .tick_all(after_reboot.advanced(40_000))
            .expect("the store records the decision");
    }
    // A second reopen inside that same boot, forty seconds later. The window has run.
    let later = HostReading::new(next_boot(), 41_000, NOON + 101_000, true);
    let mut again = Attention::open(&path, later, &opener()).expect("the store reopens");
    let repeated = again
        .apply(
            &notice(2, 2_000, "build finished", false),
            HostReading::new(next_boot(), 62_000, NOON + 122_000, true),
        )
        .expect("the store records the decision");
    assert!(
        !notified(&repeated).is_empty(),
        "sixty seconds have run since the interval restarted, so the repeat is announced rather \
         than folded for ever: {repeated:?}"
    );
}

#[test]
fn a_wait_with_no_anchor_is_not_started_again_by_every_restart() {
    // Its producer gave no anchor, so the wait starts where the host read the record. What it must
    // not do is start there again at every reopen, which would postpone the reminder for ever.
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    {
        let mut attention =
            Attention::open(&path, reading(0), &opener()).expect("the feature store opens");
        attention
            .apply(&pending_question(1, 0, question(9), true, 0), reading(0))
            .expect("the store records the decision");
    }
    // Four minutes of this boot's own clock, across two reopens of the store.
    {
        let _ = Attention::open(&path, reading(120_000), &opener()).expect("the store reopens");
    }
    let mut reopened =
        Attention::open(&path, reading(240_000), &opener()).expect("the store reopens");
    let owed = reopened
        .tick_all(reading(IDLE_REMINDER_MS + 1))
        .expect("the store records the decision");
    assert!(
        raised(&owed).contains(&AttentionRule::InputIdleReminder),
        "five minutes have run on the clock that measures them: {owed:?}"
    );
}

#[test]
fn a_wall_clock_stepped_inside_one_boot_moves_no_interval() {
    // The same forward step, without a reboot: the continuous clock is untouched, so nothing the
    // engine measures moves, and the repeat is folded exactly as it would have been.
    let mut attention = engine();
    attention
        .apply(
            &adapter_failed(1, 0),
            HostReading::new(boot(), 10_000, NOON, true),
        )
        .expect("the store records the decision");
    let stepped = HostReading::new(boot(), 12_000, NOON + 3_602_000, true);
    let climbed = attention
        .tick_all(stepped)
        .expect("the store records the decision");
    assert!(
        climbed.is_empty(),
        "an adapter that failed two seconds ago has not been down for five minutes, whatever the \
         wall clock now reads: {climbed:?}"
    );
    assert_eq!(whole_inbox(&attention)[0].level, AttentionLevel::Notable);
    let repeated = attention
        .apply(&adapter_failed(2, 1), stepped)
        .expect("the store records the decision");
    assert!(
        notified(&repeated).is_empty(),
        "and the repeat is still inside its own minute: {repeated:?}"
    );
}

#[test]
fn an_interval_a_reopen_restarted_survives_a_reopen_that_changed_nothing_else() {
    // Opening the store is what re-anchors an interval whose boot has ended, so opening is what
    // writes the new start down. A session that opened, changed nothing and closed would otherwise
    // leave the dead anchor there for the next one to find.
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    {
        let mut attention =
            Attention::open(&path, HostReading::new(boot(), 0, NOON, true), &opener())
                .expect("the feature store opens");
        attention
            .apply(
                &notice(1, 1_000, "build finished", false),
                HostReading::new(boot(), 10_000, NOON, true),
            )
            .expect("the store records the decision");
        deliver(&mut attention);
    }
    // A reboot. This open restarts the interval, and nothing else happens in this session.
    {
        let _ = Attention::open(
            &path,
            HostReading::new(next_boot(), 1_000, NOON + 60_000, true),
            &opener(),
        )
        .expect("the store reopens");
    }
    // Sixty-one seconds of that boot's own clock later.
    let mut again = Attention::open(
        &path,
        HostReading::new(next_boot(), 62_000, NOON + 121_000, true),
        &opener(),
    )
    .expect("the store reopens");
    let repeated = again
        .apply(
            &notice(2, 2_000, "build finished", false),
            HostReading::new(next_boot(), 62_000, NOON + 121_000, true),
        )
        .expect("the store records the decision");
    assert!(
        !notified(&repeated).is_empty(),
        "the window ran from where the first reopen restarted it: {repeated:?}"
    );
}

#[test]
fn a_wait_a_reopen_restarted_is_not_restarted_by_the_next_one() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    {
        let mut attention =
            Attention::open(&path, reading(0), &opener()).expect("the feature store opens");
        attention
            .apply(&pending_question(1, 0, question(9), true, 0), reading(0))
            .expect("the store records the decision");
    }
    // A reboot, then two opens of the new boot with nothing else between them.
    {
        let _ = Attention::open(
            &path,
            HostReading::new(next_boot(), 1_000, NOON, true),
            &opener(),
        )
        .expect("the store reopens");
    }
    let mut reopened = Attention::open(
        &path,
        HostReading::new(next_boot(), 1_000 + IDLE_REMINDER_MS + 1, NOON, true),
        &opener(),
    )
    .expect("the store reopens");
    let owed = reopened
        .tick_all(HostReading::new(
            next_boot(),
            1_000 + IDLE_REMINDER_MS + 1,
            NOON,
            true,
        ))
        .expect("the store records the decision");
    assert!(
        raised(&owed).contains(&AttentionRule::InputIdleReminder),
        "five minutes ran from where the first reopen restarted the wait: {owed:?}"
    );
}

#[test]
fn the_write_an_open_makes_does_not_replace_what_the_owner_before_it_committed() {
    // Opening the store reads it and writes it again, and a whole-state write replaces
    // everything. What the owner before it committed has to survive that write.
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    let who = actor("device:phone");
    let mut held = Attention::open(&path, reading(0), &opener()).expect("the feature store opens");
    held.apply(&approval(1, 1_000, "req-1"), reading(0))
        .expect("the store records the decision");
    let key = held
        .key_for(AttentionRule::PendingApproval, &approval_subject("req-1"))
        .expect("the store is this owner's");

    // One owner acknowledges, and its work is committed.
    held.acknowledge_keys(&who, std::slice::from_ref(&key), reading(1_000))
        .expect("the store records the acknowledgement");
    assert_eq!(held.revision(&who).expect("the store is this owner's"), 1);
    drop(held);

    // The next owner opens the same file. Its own opening write must not put back the state that
    // stood before the acknowledgement.
    let second = Attention::open(&path, reading(2_000), &opener()).expect("the store reopens");
    assert_eq!(
        second.revision(&who).expect("the store is this owner's"),
        1,
        "the acknowledgement another owner committed is still there"
    );
    assert!(
        second
            .inbox_as(&who, false, Content::Whole)
            .expect("the store is this owner's")
            .is_empty(),
        "and it still means what it meant"
    );
}

#[test]
fn a_second_owner_of_one_store_is_refused_before_it_reads_anything() {
    // A whole-state write replaces everything and is made from the copy its owner holds, so two
    // owners would each replace the other's work with a picture of the world that predates it.
    // The second is refused at the door, before it can read a state it would not be allowed to
    // write, and what the first owner commits is there for whoever opens after it.
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    let who = actor("device:phone");
    let mut held = Attention::open(&path, reading(0), &opener()).expect("the feature store opens");
    held.apply(&approval(1, 1_000, "req-1"), reading(0))
        .expect("the store records the decision");
    let key = held
        .key_for(AttentionRule::PendingApproval, &approval_subject("req-1"))
        .expect("the store is this owner's");

    // A second owner tries to read the state before the first one's next write lands. It never
    // gets that far.
    let refused = Attention::open(&path, reading(1_000), &opener());
    assert!(
        matches!(refused, Err(kr_attention::Error::StoreHeld { .. })),
        "a second owner is told the store is held: {refused:?}"
    );

    // The first owner's work goes in while the second is still shut out.
    held.acknowledge_keys(&who, std::slice::from_ref(&key), reading(2_000))
        .expect("the store records the acknowledgement");
    let refused = Attention::open(&path, reading(3_000), &opener());
    assert!(matches!(
        refused,
        Err(kr_attention::Error::StoreHeld { .. })
    ));

    // Once the first owner lets go, the next one opens and finds everything it committed.
    drop(held);
    let next = Attention::open(&path, reading(4_000), &opener()).expect("the store reopens");
    assert_eq!(next.revision(&who).expect("the store is this owner's"), 1);
    assert!(
        next.inbox_as(&who, false, Content::Whole)
            .expect("the store is this owner's")
            .is_empty()
    );
}

#[test]
fn one_database_is_one_owner_whatever_name_reaches_it() {
    // Ownership is of a database, not of a spelling. A second name for the same file is the same
    // store, and the second owner is refused exactly as it would be under the first name.
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    let held = Attention::open(&path, reading(0), &opener()).expect("the feature store opens");

    // A symbolic link: another path, the same database.
    let alias = directory.path().join("alias.db");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&path, &alias).expect("the link is made");
    #[cfg(windows)]
    std::os::windows::fs::symlink_file(&path, &alias).expect("the link is made");
    let refused = Attention::open(&alias, reading(1_000), &opener());
    assert!(
        matches!(refused, Err(kr_attention::Error::StoreHeld { .. })),
        "a link to the store is the store: {refused:?}"
    );

    drop(held);
    let _ = Attention::open(&alias, reading(3_000), &opener())
        .expect("the store opens under either name");
}

#[cfg(unix)]
#[test]
fn a_file_more_than_one_name_reaches_is_not_opened_at_all() {
    // A hard link is a second real name for one file, and a database is journalled under the name
    // it was opened by: two processes opening this file by one name each would keep two journals
    // of it, see neither the other's claim nor the other's writes, and leave the file the loser.
    // That is refused at the door, and the refusal says why rather than failing later on.
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    {
        let mut attention =
            Attention::open(&path, reading(0), &opener()).expect("the feature store opens");
        attention
            .apply(&approval(1, 1_000, "req-1"), reading(0))
            .expect("the store records the decision");
    }

    let second_name = directory.path().join("also.db");
    std::fs::hard_link(&path, &second_name).expect("the link is made");
    for name in [&path, &second_name] {
        let refused = Attention::open(name, reading(1_000), &opener());
        assert!(
            matches!(
                refused,
                Err(kr_attention::Error::StoreAliased { names }) if names == 2
            ),
            "neither name opens a file both of them reach: {refused:?}"
        );
    }

    // Once there is one name again, the store opens, and everything it held is still there.
    std::fs::remove_file(&second_name).expect("the link is removed");
    let reopened = Attention::open(&path, reading(2_000), &opener())
        .expect("the store opens under its one name");
    assert_eq!(
        reopened
            .inbox_as(&actor("device:phone"), true, Content::Whole)
            .expect("the store is this owner's")
            .len(),
        1,
        "the state a refusal protected is the state that comes back"
    );
}

#[test]
fn an_owner_that_is_running_keeps_its_store_however_long_it_has_been_idle() {
    // A lease is for a claim nobody can ask about. A process the host can see running is holding
    // its store whatever it has been doing, and taking it away at ten minutes would hand a second
    // owner a state the first one is still writing to.
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    let held = Attention::open(&path, reading(0), &Claimant::new(process(1), UNKNOWN))
        .expect("the feature store opens");

    let long_after = reading(kr_attention::store::OWNER_LEASE_MS * 3);
    let refused = Attention::open(&path, long_after, &Claimant::new(process(2), RUNNING));
    assert!(
        matches!(refused, Err(kr_attention::Error::StoreHeld { .. })),
        "the owner is running, so its store is not going anywhere: {refused:?}"
    );
    drop(held);
}

#[test]
fn a_store_whose_owner_has_gone_is_taken_at_once() {
    // The other half of the same rule. A worker that was killed cannot release its claim, and the
    // next one should not wait out a lease to find out what the kernel will tell it: that process
    // is gone, and the store it left is the next owner's.
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    let who = actor("device:phone");
    let mut killed = Attention::open(&path, reading(0), &Claimant::new(process(1), UNKNOWN))
        .expect("the feature store opens");
    killed
        .apply(&approval(1, 1_000, "req-1"), reading(0))
        .expect("the store records the decision");
    // Killed: no unwinding, no release, and the claim is left where it was.
    std::mem::forget(killed);

    let next = Attention::open(&path, reading(1_000), &Claimant::new(process(2), ENDED))
        .expect("the store is taken from a process that has gone");
    assert_eq!(
        next.inbox_as(&who, true, Content::Whole)
            .expect("the store is this owner's")
            .len(),
        1,
        "and everything the owner before it wrote down is there"
    );
}

/// A controller of the previous build wrote its claim on Windows with its start in whole seconds.
/// The next owner reads that claim as it was written, puts it to the host like any other, keeps
/// off a store whose owner is still running, and takes one whose owner has gone; the claim it
/// writes then names its start as the creation time.
#[test]
fn a_claim_the_previous_build_wrote_in_whole_seconds_is_read_and_replaced() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    let who = actor("device:phone");
    let mut previous = Attention::open(&path, reading(0), &Claimant::new(process(1), UNKNOWN))
        .expect("the feature store opens");
    previous
        .apply(&approval(1, 1_000, "req-1"), reading(0))
        .expect("the store records the decision");
    std::mem::forget(previous);
    let written = ProcessStartIdentity::new(
        4242,
        ProcessStartSource::WindowsProcessStartSeconds,
        1_758_700_000,
    );
    let connection = rusqlite::Connection::open(&path).expect("a second connection");
    connection
        .execute(
            "UPDATE attention_owner
                SET pid = 4242, start_source = 'windows_process_start_seconds',
                    start_value = 1758700000
              WHERE id = 0",
            [],
        )
        .expect("the claim is the previous build's");
    let this_build = |number: u64| {
        ProcessStartIdentity::new(
            number,
            ProcessStartSource::WindowsProcessCreationTime,
            17_587_000_001_234_567 + number,
        )
    };

    let asked = std::sync::Mutex::new(Vec::new());
    let running = |held: &ProcessStartIdentity| {
        asked.lock().expect("the list").push(held.clone());
        Liveness::Running
    };
    let refused = Attention::open(
        &path,
        reading(1_000),
        &Claimant::new(this_build(2), &running),
    );
    assert!(
        matches!(refused, Err(kr_attention::Error::StoreHeld { .. })),
        "the previous owner is running, so its store is not taken: {refused:?}"
    );
    assert_eq!(
        *asked.lock().expect("the list"),
        [written],
        "the host is asked about the claim as it was written"
    );

    let next = Attention::open(&path, reading(2_000), &Claimant::new(this_build(2), ENDED))
        .expect("the store is taken from a previous owner that has gone");
    assert_eq!(
        next.inbox_as(&who, true, Content::Whole)
            .expect("the store is this owner's")
            .len(),
        1,
        "and everything the owner before it wrote down is there"
    );
    let claimed: (i64, String, i64) = connection
        .query_row(
            "SELECT pid, start_source, start_value FROM attention_owner WHERE id = 0",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .expect("reads the claim");
    assert_eq!(
        claimed,
        (
            2,
            "windows_process_creation_time".to_owned(),
            17_587_000_001_234_569
        )
    );
}

#[test]
fn a_claim_nobody_can_ask_about_stands_until_its_lease_runs_out() {
    // Where the platform will not say whether a process is alive, the claim's own lease decides.
    // Reading a refused query as death would take a store out from under a process still writing
    // to it, so the wait is what that uncertainty costs.
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    let killed = Attention::open(&path, reading(0), &Claimant::new(process(1), UNKNOWN))
        .expect("the feature store opens");
    std::mem::forget(killed);

    let inside = kr_attention::store::OWNER_LEASE_MS - 1_000;
    let refused = Attention::open(&path, reading(inside), &Claimant::new(process(2), UNKNOWN));
    assert!(
        matches!(refused, Err(kr_attention::Error::StoreHeld { .. })),
        "nobody can say the owner has gone, so its claim stands: {refused:?}"
    );

    let past = kr_attention::store::OWNER_LEASE_MS + 1_000;
    let _ = Attention::open(&path, reading(past), &Claimant::new(process(2), UNKNOWN))
        .expect("the lease has run out, so the store is taken");
}

#[test]
fn an_owner_whose_store_was_taken_answers_nothing_more() {
    // The state an owner holds is the state as it was before it lost the store. Writing that back
    // would replace everything the owner that took it has done since, so the write is refused and
    // the store is read again by whoever opens it next.
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    let who = actor("device:phone");
    let mut first = Attention::open(&path, reading(0), &Claimant::new(process(1), UNKNOWN))
        .expect("the feature store opens");
    first
        .apply(&approval(1, 1_000, "req-1"), reading(0))
        .expect("the store records the decision");
    let key = first
        .key_for(AttentionRule::PendingApproval, &approval_subject("req-1"))
        .expect("the store is this owner's");

    // The second owner is told the first one's process has gone, and takes the store.
    let mut second = Attention::open(&path, reading(1_000), &Claimant::new(process(2), ENDED))
        .expect("the store is taken from a process that has gone");
    second
        .acknowledge_keys(&who, std::slice::from_ref(&key), reading(2_000))
        .expect("the store records the acknowledgement");

    // The first owner is still holding its copy of the state, and is refused.
    let refused = first.tick_all(reading(3_000));
    assert!(
        matches!(refused, Err(kr_attention::Error::StoreTaken)),
        "the store is not this owner's to write: {refused:?}"
    );

    // And it answers nothing else either. What it holds is the state as it was before the store
    // went, so the item the second owner acknowledged still looks outstanding in it, and serving
    // that would be answering about a session this value no longer has.
    assert!(
        matches!(
            first.inbox_as(&who, true, Content::Whole),
            Err(kr_attention::Error::StoreTaken)
        ),
        "a value that lost the store reads nothing from it"
    );
    assert!(matches!(
        first.revision(&who),
        Err(kr_attention::Error::StoreTaken)
    ));
    assert!(
        matches!(
            first.take_announcements(&|_| true),
            Err(kr_attention::Error::StoreTaken)
        ),
        "and offers no announcement about a condition somebody else may have resolved"
    );
    assert!(
        matches!(
            first.read_as(&who, &page(), reading(3_000), Content::Whole),
            Err(kr_attention::Error::StoreTaken)
        ),
        "a page of that inbox is the same stale answer, and is refused too"
    );
    assert!(matches!(
        first.reviews_as(&who, session(1), None, MAX_REVIEW_SUBJECTS),
        Err(kr_attention::Error::StoreTaken)
    ));
    assert!(matches!(
        first.check_actor(&who),
        Err(kr_attention::Error::StoreTaken)
    ));

    // Letting go gives up its own claim and nothing else, so the second owner still holds the
    // store and a third opener is still shut out.
    drop(first);
    let refused = Attention::open(&path, reading(4_000), &Claimant::new(process(3), RUNNING));
    assert!(
        matches!(refused, Err(kr_attention::Error::StoreHeld { .. })),
        "the owner that took the store still holds it: {refused:?}"
    );

    // And what the second owner committed is what the store holds.
    drop(second);
    let after = Attention::open(&path, reading(5_000), &Claimant::new(process(4), UNKNOWN))
        .expect("the store reopens");
    assert_eq!(after.revision(&who).expect("the store is this owner's"), 1);
    assert!(
        after
            .inbox_as(&who, false, Content::Whole)
            .expect("the store is this owner's")
            .is_empty()
    );
}

// ----- An item's date follows its earliest occurrence ---------------------------------------

/// What a device whose history starts `bound_ms` after noon is shown of session one's inbox.
fn shown_to_phone(attention: &Attention, bound_ms: u64) -> Vec<AttentionItem> {
    let admits_one = |candidate: SessionId| candidate == session(1);
    attention
        .inbox(
            &actor("device:phone"),
            &device_from(&admits_one, NOON + bound_ms),
            true,
        )
        .expect("the store is this owner's")
}

/// A late repeat of a condition, dated before the moment a device's history starts, is the
/// condition's earliest occurrence, so the device that reaches only what came after the bound is no
/// longer shown it: its count never includes an occurrence from before the bound.
#[test]
fn a_late_repeat_dated_before_a_device_s_bound_hides_the_item_from_it() {
    let mut attention = engine();
    attention
        .apply(&approval(1, 100, "req-1"), reading(0))
        .expect("the store records the decision");
    assert_eq!(
        shown_to_phone(&attention, 90).len(),
        1,
        "the first occurrence is dated inside the bound"
    );

    attention
        .apply(&approval(2, 80, "req-1"), reading(1_000))
        .expect("the store records the decision");
    assert!(
        shown_to_phone(&attention, 90).is_empty(),
        "an occurrence dated before the bound is not the device's to be counted"
    );
    let owner = whole_inbox(&attention);
    assert_eq!(owner.len(), 1);
    assert_eq!(owner[0].first_seen_ms, TimestampMs::new(NOON + 80));
    assert_eq!(owner[0].occurrences, U64::new(2));
}

#[test]
fn a_repeat_dated_inside_the_bound_keeps_the_item_with_its_count() {
    let mut attention = engine();
    attention
        .apply(&approval(1, 100, "req-1"), reading(0))
        .expect("the store records the decision");
    attention
        .apply(&approval(2, 150, "req-1"), reading(1_000))
        .expect("the store records the decision");

    let shown = shown_to_phone(&attention, 90);
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].occurrences, U64::new(2));
    assert_eq!(
        shown[0].first_seen_ms,
        TimestampMs::new(NOON + 100),
        "a later occurrence does not move the first date"
    );
}

/// An idle reminder is dated by the question it is about and never by the moment it fired. A late
/// repeat of the question moves the question's date, and so hides the reminder from a device that
/// does not reach it; the reminder's own date stays where it was set.
#[test]
fn an_idle_reminder_is_dated_by_its_question() {
    let mut attention = engine();
    attention
        .apply(
            &pending_question(1, 100, question(9), true, 100),
            reading(0),
        )
        .expect("the store records the decision");
    attention
        .apply(&pending_question(2, 80, question(9), true, 80), reading(0))
        .expect("the store records the decision");
    let due = attention
        .tick_all(reading(IDLE_REMINDER_MS))
        .expect("the store records the decision");
    assert!(raised(&due).contains(&AttentionRule::InputIdleReminder));
    assert!(
        shown_to_phone(&attention, 90).is_empty(),
        "a question dated before the bound takes its reminder with it"
    );

    let owner = whole_inbox(&attention);
    let asked = owner
        .iter()
        .find(|item| item.rule == AttentionRule::PendingInput)
        .expect("the question is in the inbox");
    let reminder = owner
        .iter()
        .find(|item| item.rule == AttentionRule::InputIdleReminder)
        .expect("the reminder is in the inbox");
    assert_eq!(asked.first_seen_ms, TimestampMs::new(NOON + 80));
    assert_eq!(
        reminder.first_seen_ms,
        TimestampMs::new(NOON + IDLE_REMINDER_MS),
        "the reminder's own date is the moment it fired"
    );
}

/// What the store holds of an item whose date moved back survives every way the host reads and
/// writes the store again: the reopen that re-anchors every interval (which replaces every row),
/// a later write, and one more reopen. The columns are the ones an earlier release reads.
#[test]
fn an_item_dated_by_an_earlier_repeat_keeps_its_date_and_count_through_every_rewrite() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    let written = {
        let mut attention =
            Attention::open(&path, reading(0), &opener()).expect("the feature store opens");
        attention
            .apply(&approval(1, 100, "req-1"), reading(0))
            .expect("the store records the decision");
        attention
            .apply(&approval(2, 80, "req-1"), reading(1_000))
            .expect("the store records the decision");
        let item = whole_inbox(&attention).remove(0);
        assert_eq!(item.first_seen_ms, TimestampMs::new(NOON + 80));
        assert_eq!(item.occurrences, U64::new(2));
        item
    };

    let after_reopen = {
        let attention =
            Attention::open(&path, reading(10_000), &opener()).expect("the store reopens");
        let item = whole_inbox(&attention).remove(0);
        assert_eq!(item.first_seen_ms, written.first_seen_ms);
        assert_eq!(item.occurrences, written.occurrences);
        item
    };
    assert_eq!(after_reopen, written);

    {
        let mut attention =
            Attention::open(&path, reading(20_000), &opener()).expect("the store reopens");
        attention
            .apply(&approval(3, 150, "req-1"), reading(30_000))
            .expect("the store records the decision");
    }
    let attention = Attention::open(&path, reading(40_000), &opener()).expect("the store reopens");
    let item = whole_inbox(&attention).remove(0);
    assert_eq!(item.first_seen_ms, TimestampMs::new(NOON + 80));
    assert_eq!(item.occurrences, U64::new(3));
}

/// An item stored before an item's date followed its earliest occurrence may already count a repeat
/// dated before its first date, and nothing records which: it keeps the count it was stored with,
/// and a device that reaches its first date is still shown it. Only a repeat from now on moves the
/// date back.
#[test]
fn an_item_stored_with_a_repeat_dated_before_its_first_keeps_its_count() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    {
        let mut attention =
            Attention::open(&path, reading(0), &opener()).expect("the feature store opens");
        attention
            .apply(&approval(1, 100, "req-1"), reading(0))
            .expect("the store records the decision");
    }
    // The store as a build before the date followed the earliest occurrence wrote it after a late
    // repeat: the count is two and the last occurrence is dated before the first.
    let raw = rusqlite::Connection::open(&path).expect("the file opens");
    raw.execute(
        "UPDATE attention_items SET occurrences = 2, last_seen_ms = ?1",
        [i64::try_from(NOON + 80).expect("a moment")],
    )
    .expect("the stored shape");
    drop(raw);

    let mut attention =
        Attention::open(&path, reading(10_000), &opener()).expect("the old store opens");
    let owner = whole_inbox(&attention).remove(0);
    assert_eq!(owner.occurrences, U64::new(2), "the stored count stays");
    assert_eq!(owner.first_seen_ms, TimestampMs::new(NOON + 100));
    assert_eq!(owner.last_seen_ms, TimestampMs::new(NOON + 80));
    assert_eq!(
        shown_to_phone(&attention, 90).len(),
        1,
        "a device that reaches the first date is still shown the item with its count"
    );

    attention
        .apply(&approval(2, 95, "req-1"), reading(20_000))
        .expect("the store records the decision");
    let later = whole_inbox(&attention).remove(0);
    assert_eq!(later.occurrences, U64::new(3));
}

// ----- The revision a bounded device is shown ---------------------------------------------------

/// A store at `path` that derives its keys and numbers under one fixed secret, so that what a
/// device is shown is the same in every run of a test.
fn store_under_a_fixed_secret(path: &std::path::Path) -> Attention {
    {
        let mut attention =
            Attention::open(path, reading(0), &opener()).expect("the feature store opens");
        attention
            .set_quiet_hours(Some(quiet_over_noon()))
            .expect("the store records the window, and with it the secret");
    }
    let raw = rusqlite::Connection::open(path).expect("the file opens");
    let changed = raw
        .execute(
            "UPDATE attention_key_secret SET secret = ?1 WHERE id = 0",
            [vec![7_u8; 32]],
        )
        .expect("the secret is replaced");
    assert_eq!(changed, 1, "the store holds one secret");
    drop(raw);
    let mut attention = Attention::open(path, reading(0), &opener()).expect("the store reopens");
    attention
        .set_quiet_hours(None)
        .expect("the store clears the window");
    attention
}

/// The revision the host holds for an item.
fn host_revision(attention: &Attention, key: &AttentionKey) -> u64 {
    attention
        .engine()
        .expect("the store is this owner's")
        .item(key)
        .expect("the item is held")
        .revision
}

/// The token a device whose history starts `bound_ms` after noon is shown for one revision of one
/// item, drawn here from the store's secret and the inputs the rule names: the key, the revision
/// and the bound.
fn token_of(attention: &Attention, key: &AttentionKey, revision: u64, bound_ms: u64) -> u64 {
    attention
        .engine()
        .expect("the store is this owner's")
        .key_secret()
        .token(
            kr_protocol::numbering::Domain::Revision,
            &kr_crypto::numbering::Subject::new("item", key.as_str().as_bytes()),
            revision,
            NOON + bound_ms,
        )
}

fn naming(key: &AttentionKey, revision: u64) -> AttentionItemRevision {
    AttentionItemRevision {
        key: key.clone(),
        revision: U64::new(revision),
    }
}

/// The number a device whose history starts `bound_ms` after noon is shown for one item.
fn shown_number(attention: &Attention, bound_ms: u64, key: &AttentionKey) -> u64 {
    shown_to_phone(attention, bound_ms)
        .into_iter()
        .find(|item| &item.key == key)
        .expect("the device is shown the item")
        .revision
        .get()
}

fn req_key(attention: &Attention, request: &str) -> AttentionKey {
    key(
        attention,
        AttentionRule::PendingApproval,
        &approval_subject(request),
    )
}

/// An item that ends and comes back under one key is new work: the revision the first
/// incarnation had acknowledges nothing at the second, whatever the viewer.
#[test]
fn a_revision_from_before_an_item_ended_and_came_back_acknowledges_nothing() {
    let mut attention = engine();
    let phone = actor("device:phone");
    attention
        .apply(&approval(1, 100, "req-1"), reading(0))
        .expect("the store records the decision");
    let key = req_key(&attention, "req-1");
    let first = host_revision(&attention, &key);
    attention
        .apply(&approval_resolved(2, 200, "req-1"), reading(200))
        .expect("the store records the decision");
    attention
        .apply(&approval(3, 300, "req-1"), reading(300))
        .expect("the store records the decision");
    let second = host_revision(&attention, &key);
    assert!(
        second > first,
        "the host's counter never hands one out again"
    );

    let old = attention
        .acknowledge(&phone, &Viewer::Owner, &[naming(&key, first)], reading(400))
        .expect("an old revision is answered");
    assert!(old.acknowledged.is_empty());
    assert_eq!(old.stale, vec![key.clone()]);
    let current = attention
        .acknowledge(
            &phone,
            &Viewer::Owner,
            &[naming(&key, second)],
            reading(500),
        )
        .expect("the current revision is answered");
    assert_eq!(current.acknowledged, vec![key]);
}

/// The same through the numbers a device with a bound is shown: each incarnation is shown the token
/// of its own revision, the token of an earlier incarnation acknowledges nothing at a later one,
/// and the token shown for the later one acknowledges it. The store's secret is fixed, so the
/// tokens of the six incarnations are the same in every run, and the case checks every earlier
/// token against every later incarnation: a compare that put tokens in order would take one.
#[test]
fn a_token_shown_for_an_incarnation_of_an_item_covers_that_incarnation_alone() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let mut attention = store_under_a_fixed_secret(&directory.path().join("attention.db"));
    let admits_one = |candidate: SessionId| candidate == session(1);
    let device = device_from(&admits_one, NOON + 90);
    let phone = actor("device:phone");
    let key = req_key(&attention, "req-1");
    let mut shown: Vec<u64> = Vec::new();
    let mut sequence = 0;
    for incarnation in 0..6_u64 {
        let at = 100 + 10 * incarnation;
        sequence += 1;
        attention
            .apply(&approval(sequence, at, "req-1"), reading(at))
            .expect("the store records the decision");
        let number = shown_number(&attention, 90, &key);
        assert_eq!(
            number,
            token_of(&attention, &key, host_revision(&attention, &key), 90),
            "incarnation {incarnation} is shown the token of its revision"
        );
        for (earlier, old) in shown.iter().enumerate() {
            let answer = attention
                .acknowledge(&phone, &device, &[naming(&key, *old)], reading(at))
                .expect("an old token is answered and not refused");
            assert!(
                answer.acknowledged.is_empty(),
                "the token shown for incarnation {earlier} acknowledges incarnation {incarnation}"
            );
            assert_eq!(answer.stale, vec![key.clone()]);
        }
        let taken = attention
            .acknowledge(&phone, &device, &[naming(&key, number)], reading(at))
            .expect("the current token is answered");
        assert_eq!(
            taken.acknowledged,
            vec![key.clone()],
            "incarnation {incarnation}"
        );
        shown.push(number);
        sequence += 1;
        attention
            .apply(
                &approval_resolved(sequence, at + 5, "req-1"),
                reading(at + 5),
            )
            .expect("the store records the decision");
    }
    // With this secret the token shown for incarnation 0 is above the one shown for incarnation 1,
    // and the one for incarnation 3 is above the one for incarnation 4. A compare that put tokens
    // in order would take the earlier token of each pair for the later incarnation, and the loop
    // above would find it; no number here depends on chance.
    assert!(shown[0] > shown[1] && shown[3] > shown[4], "{shown:?}");
    let distinct: BTreeSet<_> = shown.iter().collect();
    assert_eq!(distinct.len(), shown.len(), "no two incarnations share one");
}

/// What a device with a bound is shown as an item's revision is the token of the item's key, its
/// revision and the device's bound: the same on every read, new at each occurrence, unrelated
/// between two items and between two bounds, and no raise of an item the device is not shown
/// changes any of them.
#[test]
fn the_revision_a_bounded_device_is_shown_is_the_token_of_the_item_the_revision_and_the_bound() {
    let mut attention = engine();
    attention
        .apply(&approval(1, 100, "req-1"), reading(0))
        .expect("the store records the decision");
    attention
        .apply(&approval(2, 110, "req-2"), reading(0))
        .expect("the store records the decision");
    let (first, second) = (req_key(&attention, "req-1"), req_key(&attention, "req-2"));

    let number_of_first = shown_number(&attention, 90, &first);
    let number_of_second = shown_number(&attention, 90, &second);
    assert_eq!(
        number_of_first,
        token_of(&attention, &first, host_revision(&attention, &first), 90)
    );
    assert_eq!(
        number_of_second,
        token_of(&attention, &second, host_revision(&attention, &second), 90)
    );
    assert_eq!(
        number_of_first,
        shown_number(&attention, 90, &first),
        "twice"
    );
    assert_ne!(number_of_first, number_of_second, "two items");
    assert_ne!(
        number_of_first,
        shown_number(&attention, 95, &first),
        "two bounds"
    );
    assert_ne!(
        number_of_first,
        host_revision(&attention, &first),
        "the host's own number is not what is shown"
    );

    attention
        .apply(&approval(3, 120, "req-1"), reading(0))
        .expect("the store records the decision");
    let after_occurrence = shown_number(&attention, 90, &first);
    assert_ne!(after_occurrence, number_of_first, "each occurrence");
    assert_eq!(
        after_occurrence,
        token_of(&attention, &first, host_revision(&attention, &first), 90)
    );
    assert_eq!(shown_number(&attention, 90, &second), number_of_second);

    // An item dated before the bound is not the device's; its raise is not something the device
    // can see by what happens to the numbers of the items it is shown.
    attention
        .apply(&approval(4, 50, "req-hidden"), reading(0))
        .expect("the store records the decision");
    assert_eq!(shown_to_phone(&attention, 90).len(), 2);
    assert_eq!(shown_number(&attention, 90, &first), after_occurrence);
    assert_eq!(shown_number(&attention, 90, &second), number_of_second);
}

/// A token that is the item's current one acknowledges it. Any other number, an older token, one
/// that was never given or the host's own revision, records nothing, is answered as stale and is
/// not refused.
#[test]
fn a_current_token_acknowledges_and_any_other_number_records_nothing_and_is_not_refused() {
    let mut attention = engine();
    let admits_one = |candidate: SessionId| candidate == session(1);
    let device = device_from(&admits_one, NOON + 90);
    let phone = actor("device:phone");
    attention
        .apply(&approval(1, 100, "req-1"), reading(0))
        .expect("the store records the decision");
    let key = req_key(&attention, "req-1");
    let old = shown_number(&attention, 90, &key);
    attention
        .apply(&approval(2, 150, "req-1"), reading(1_000))
        .expect("the store records the decision");
    let current = shown_number(&attention, 90, &key);
    assert_ne!(old, current);

    for other in [
        old,
        old.wrapping_add(1),
        current.wrapping_add(1),
        7,
        host_revision(&attention, &key),
        u64::MAX >> 4,
    ] {
        let answer = attention
            .acknowledge(&phone, &device, &[naming(&key, other)], reading(2_000))
            .expect("a number that is not the current token is answered and not refused");
        assert!(answer.acknowledged.is_empty(), "{other}");
        assert_eq!(answer.stale, vec![key.clone()], "{other}");
        assert_eq!(
            answer.revision,
            U64::new(0),
            "nothing was recorded for {other}"
        );
    }
    assert_eq!(
        attention
            .inbox(&phone, &device, false)
            .expect("the store is this owner's")
            .len(),
        1,
        "the item is still outstanding for the actor"
    );

    let taken = attention
        .acknowledge(&phone, &device, &[naming(&key, current)], reading(3_000))
        .expect("the current token is answered");
    assert_eq!(taken.acknowledged, vec![key]);
    assert!(taken.stale.is_empty());
    assert_eq!(taken.revision, U64::new(1));
    assert!(
        attention
            .inbox(&phone, &device, false)
            .expect("the store is this owner's")
            .is_empty()
    );
}

/// The check a host makes before it dispatches an acknowledgement and the acknowledgement itself
/// answer one way for every request: no refusal for naming a revision past the item's own reaches
/// a device with a bound, whatever number it names, and the owner is still refused one.
#[test]
fn the_admission_check_and_the_execution_give_one_answer_for_a_bounded_device() {
    let mut attention = engine();
    let admits_one = |candidate: SessionId| candidate == session(1);
    let device = device_from(&admits_one, NOON + 90);
    let phone = actor("device:phone");
    attention
        .apply(&approval(1, 100, "req-1"), reading(0))
        .expect("the store records the decision");
    let key = req_key(&attention, "req-1");
    let raw = host_revision(&attention, &key);
    let current = shown_number(&attention, 90, &key);
    let requests = [
        vec![naming(&key, current)],
        vec![naming(&key, token_of(&attention, &key, raw, 95))],
        vec![naming(&key, raw)],
        vec![naming(&key, raw + 100)],
        vec![naming(&key, u64::MAX >> 4)],
        vec![naming(&key, current), naming(&key, raw + 100)],
    ];
    for request in &requests {
        let admitted = attention.check_revisions(&device, request);
        let executed = attention.acknowledge(&phone, &device, request, reading(1_000));
        assert!(admitted.is_ok(), "{request:?}: {admitted:?}");
        assert!(executed.is_ok(), "{request:?}: {executed:?}");
    }

    let ahead = [naming(&key, raw + 100)];
    assert!(matches!(
        attention.check_revisions(&Viewer::Owner, &ahead),
        Err(kr_attention::Error::RevisionAhead { .. })
    ));
    assert!(matches!(
        attention.acknowledge(&phone, &Viewer::Owner, &ahead, reading(2_000)),
        Err(kr_attention::Error::RevisionAhead { .. })
    ));
}

/// The owner and a device whose grant starts at the beginning of time are shown the host's own
/// revision, and a revision past an item's own is refused for them as before.
#[test]
fn the_owner_and_a_device_from_the_beginning_of_time_are_shown_the_host_s_revision() {
    let mut attention = engine();
    let admits_one = |candidate: SessionId| candidate == session(1);
    let whole = device_from(&admits_one, 0);
    let phone = actor("device:phone");
    attention
        .apply(&approval(1, 100, "req-1"), reading(0))
        .expect("the store records the decision");
    let key = req_key(&attention, "req-1");
    let raw = host_revision(&attention, &key);

    assert_eq!(whole_inbox(&attention)[0].revision, U64::new(raw));
    assert_eq!(
        attention
            .inbox(&phone, &whole, true)
            .expect("the store is this owner's")[0]
            .revision,
        U64::new(raw)
    );
    let ahead = [naming(&key, raw + 100)];
    for viewer in [&Viewer::Owner, &whole] {
        assert!(matches!(
            attention.check_revisions(viewer, &ahead),
            Err(kr_attention::Error::RevisionAhead { revision, current, .. })
                if revision == raw + 100 && current == raw
        ));
        assert!(matches!(
            attention.acknowledge(&phone, viewer, &ahead, reading(1_000)),
            Err(kr_attention::Error::RevisionAhead { .. })
        ));
    }
    let taken = attention
        .acknowledge(&phone, &whole, &[naming(&key, raw)], reading(2_000))
        .expect("the revision is answered");
    assert_eq!(taken.acknowledged, vec![key]);
}

/// A named limit: attention restored from an older copy takes back a lower revision counter, so an
/// item that returns after the restore can take a revision for which a device holds an old token,
/// and that token acknowledges it.
#[test]
fn attention_restored_from_an_older_copy_can_hand_a_returning_item_a_revision_an_old_token_names() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    let older = directory.path().join("older.db");
    let admits_one = |candidate: SessionId| candidate == session(1);
    let device = device_from(&admits_one, NOON + 90);
    let phone = actor("device:phone");

    {
        let mut attention = store_under_a_fixed_secret(&path);
        attention
            .apply(&approval(1, 100, "req-1"), reading(0))
            .expect("the store records the decision");
    }
    std::fs::copy(&path, &older).expect("the copy is taken");

    let held_token = {
        let mut attention =
            Attention::open(&path, reading(10_000), &opener()).expect("the store reopens");
        attention
            .apply(&approval(2, 150, "req-2"), reading(10_000))
            .expect("the store records the decision");
        let key = req_key(&attention, "req-2");
        shown_number(&attention, 90, &key)
    };

    std::fs::copy(&older, &path).expect("the older copy is restored");
    let mut restored =
        Attention::open(&path, reading(20_000), &opener()).expect("the restored store opens");
    restored
        .apply(&approval(2, 150, "req-2"), reading(20_000))
        .expect("the store records the decision");
    let key = req_key(&restored, "req-2");
    assert_eq!(
        shown_number(&restored, 90, &key),
        held_token,
        "the returning item takes the revision the lost one had"
    );
    let taken = restored
        .acknowledge(
            &phone,
            &device,
            &[naming(&key, held_token)],
            reading(21_000),
        )
        .expect("the token is answered");
    assert_eq!(
        taken.acknowledged,
        vec![key],
        "the old token acknowledges it"
    );
}

/// A device whose history has a bound that names a number past the one it was shown, for an item it
/// is shown and for one it is not, is answered stale and not refused, and the answer is the same
/// for an item outside its history as for a key the host never held: nothing is recorded for the
/// device's actor, no item changes, and the owner's record of the items is what it was. So the
/// number tells the device nothing of an item outside its history and changes nothing of one.
#[test]
fn a_bounded_device_that_names_a_number_ahead_of_what_it_was_shown_learns_and_changes_nothing() {
    let mut attention = engine();
    attention
        .apply(&approval(1, 100, "req-1"), reading(0))
        .expect("the store records the decision");
    attention
        .apply(&approval(2, 50, "req-hidden"), reading(0))
        .expect("the store records the decision");
    let admits_one = |candidate: SessionId| candidate == session(1);
    let device = device_from(&admits_one, NOON + 90);
    let phone = actor("device:phone");
    let (shown_key, hidden_key) = (
        req_key(&attention, "req-1"),
        req_key(&attention, "req-hidden"),
    );
    let never_raised = req_key(&attention, "req-never");
    assert_eq!(shown_to_phone(&attention, 90).len(), 1, "only the first");
    let before = whole_inbox(&attention);
    let (shown_revision, hidden_revision) = (
        host_revision(&attention, &shown_key),
        host_revision(&attention, &hidden_key),
    );
    let shown = shown_number(&attention, 90, &shown_key);

    let past_what_it_was_shown = [
        shown.wrapping_add(1),
        shown_revision + 100,
        hidden_revision + 1,
        u64::MAX >> 4,
    ];
    for named in past_what_it_was_shown {
        let mut answers = Vec::new();
        for key in [&shown_key, &hidden_key, &never_raised] {
            let request = [naming(key, named)];
            attention
                .check_revisions(&device, &request)
                .expect("a number ahead of what the device was shown is not refused at admission");
            let answer = attention
                .acknowledge(&phone, &device, &request, reading(1_000))
                .expect("and is not refused at execution");
            assert!(answer.acknowledged.is_empty(), "{key:?} {named}");
            assert_eq!(answer.stale, vec![key.clone()], "{named}");
            assert_eq!(answer.revision, U64::new(0), "nothing was recorded");
            answers.push(answer);
        }
        let [_, hidden, never] = <[_; 3]>::try_from(answers).expect("one answer for each key");
        assert_eq!(
            AttentionAcknowledgeResult {
                stale: vec![never_raised.clone()],
                ..hidden
            },
            never,
            "an item outside the device's history is answered as a key the host never held: {named}"
        );
    }

    assert_eq!(
        attention
            .revision(&phone)
            .expect("the store is this owner's"),
        0,
        "the device's actor has acknowledged nothing"
    );
    assert_eq!(
        attention
            .inbox(&phone, &Viewer::Owner, false)
            .expect("the store is this owner's")
            .len(),
        2,
        "the owner's record holds both items outstanding for the device's actor"
    );
    assert_eq!(whole_inbox(&attention), before, "no item changed");
    assert_eq!(host_revision(&attention, &shown_key), shown_revision);
    assert_eq!(host_revision(&attention, &hidden_key), hidden_revision);
    assert_eq!(shown_number(&attention, 90, &shown_key), shown);
}

/// A bounded device's acknowledgement is recorded at the host's own revision of the item, and not
/// at the number the device named. That number is a token far above any revision the host hands
/// out; recorded as it stands it would cover every later occurrence, and a repeat of the condition
/// would never be outstanding again for the device that acknowledged the first.
#[test]
fn a_bounded_device_s_acknowledgement_is_recorded_at_the_host_s_revision_so_a_repeat_is_outstanding_again()
 {
    let mut attention = engine();
    let admits_one = |candidate: SessionId| candidate == session(1);
    let device = device_from(&admits_one, NOON + 90);
    let phone = actor("device:phone");
    attention
        .apply(&approval(1, 100, "req-1"), reading(0))
        .expect("the store records the decision");
    let key = req_key(&attention, "req-1");
    let first = shown_number(&attention, 90, &key);

    let taken = attention
        .acknowledge(&phone, &device, &[naming(&key, first)], reading(1_000))
        .expect("the current token is answered");
    assert_eq!(taken.acknowledged, vec![key.clone()]);
    assert_eq!(taken.revision, U64::new(1));
    assert!(
        attention
            .inbox(&phone, &device, false)
            .expect("the store is this owner's")
            .is_empty(),
        "the occurrence the device saw is acknowledged"
    );

    attention
        .apply(&approval(2, 150, "req-1"), reading(2_000))
        .expect("the store records the decision");
    let outstanding = attention
        .inbox(&phone, &device, false)
        .expect("the store is this owner's");
    assert_eq!(
        outstanding.len(),
        1,
        "the condition occurred again inside the device's history, so the item is outstanding again"
    );
    let second = shown_number(&attention, 90, &key);
    assert_ne!(first, second, "the repeat is shown under a new token");
    assert_eq!(outstanding[0].revision.get(), second);

    let old = attention
        .acknowledge(&phone, &device, &[naming(&key, first)], reading(3_000))
        .expect("the earlier token is answered and not refused");
    assert!(old.acknowledged.is_empty());
    assert_eq!(old.stale, vec![key.clone()]);
    assert_eq!(old.revision, U64::new(1), "nothing was recorded");
    assert_eq!(
        attention
            .inbox(&phone, &device, false)
            .expect("the store is this owner's")
            .len(),
        1
    );

    let taken = attention
        .acknowledge(&phone, &device, &[naming(&key, second)], reading(4_000))
        .expect("the new token is answered");
    assert_eq!(taken.acknowledged, vec![key]);
    assert!(taken.stale.is_empty());
    assert_eq!(taken.revision, U64::new(2));
    assert!(
        attention
            .inbox(&phone, &device, false)
            .expect("the store is this owner's")
            .is_empty()
    );
}

/// A token is drawn from an item's key, its revision and a bound, and from nothing of the device
/// that holds it, so two devices with one bound are shown one number for an item. A device that is
/// not shown the item learns and records nothing by naming that number, whatever the other device
/// was shown, and it is answered as it is for a key the host never held.
#[test]
fn a_token_shown_to_one_device_acknowledges_nothing_for_another_device_of_the_same_bound() {
    let mut attention = engine();
    let admits_one = |candidate: SessionId| candidate == session(1);
    let admits_two = |candidate: SessionId| candidate == session(2);
    let first_device = device_from(&admits_one, NOON + 90);
    let second_device = Viewer::Device(DeviceScope {
        grant_id: GrantId::new(Uuid::from_bytes([2; 16])),
        session_view: true,
        automation_manage: false,
        host_manage: false,
        items_readable: false,
        admits_session: &admits_two,
        history_from_ms: NOON + 90,
        change_set_floor: &|_| None,
        change_set_holds: &|_, _| false,
    });
    let (phone, tablet) = (actor("device:phone"), actor("device:tablet"));
    attention
        .apply(&approval(1, 100, "req-1"), reading(0))
        .expect("the store records the decision");
    let key = req_key(&attention, "req-1");
    let never_raised = req_key(&attention, "req-never");
    let token = shown_number(&attention, 90, &key);
    assert!(
        attention
            .inbox(&tablet, &second_device, true)
            .expect("the store is this owner's")
            .is_empty(),
        "the second device is not shown the item"
    );

    let answer = attention
        .acknowledge(
            &tablet,
            &second_device,
            &[naming(&key, token)],
            reading(1_000),
        )
        .expect("a token another device was shown is answered and not refused");
    assert!(answer.acknowledged.is_empty(), "nothing is acknowledged");
    assert_eq!(answer.stale, vec![key.clone()]);
    assert_eq!(answer.revision, U64::new(0), "nothing was recorded");
    let unknown = attention
        .acknowledge(
            &tablet,
            &second_device,
            &[naming(&never_raised, token)],
            reading(1_000),
        )
        .expect("a key the host never held is answered");
    assert_eq!(
        AttentionAcknowledgeResult {
            stale: vec![key.clone()],
            ..unknown
        },
        answer,
        "the item reads as a key the host never held"
    );
    assert_eq!(
        attention
            .inbox(&tablet, &Viewer::Owner, false)
            .expect("the store is this owner's")
            .len(),
        1,
        "the item is outstanding for the second device's actor"
    );

    let taken = attention
        .acknowledge(
            &phone,
            &first_device,
            &[naming(&key, token)],
            reading(2_000),
        )
        .expect("the token is answered for the device that was shown it");
    assert_eq!(taken.acknowledged, vec![key]);
    assert_eq!(taken.revision, U64::new(1));
}

// ----- One place an item is dropped -------------------------------------------------------------

/// The name of the function a line of source opens, when it opens one: the word after the first
/// `fn` of the line, whatever stands before it (a visibility, `const`, `async`, `unsafe`).
fn function_opened_by(trimmed: &str) -> Option<String> {
    let at = trimmed.match_indices("fn ").map(|(at, _)| at).find(|at| {
        trimmed[..*at]
            .chars()
            .next_back()
            .is_none_or(|before| !(before.is_alphanumeric() || before == '_'))
    })?;
    let name: String = trimmed[at + 3..]
        .chars()
        .take_while(|character| character.is_alphanumeric() || *character == '_')
        .collect();
    (!name.is_empty()).then_some(name)
}

/// `line` with the inside of each string and character literal, and a `//` comment that ends it,
/// blanked to spaces, so that every offset stays where it was. `in_text` carries a string that
/// runs on past the end of the line. Raw strings and block comments are not read.
fn without_literals(line: &str, in_text: &mut bool) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut code = String::with_capacity(line.len());
    let mut at = 0;
    while at < chars.len() {
        let (mut taken, mut blank) = (1, *in_text);
        match chars[at] {
            '\\' if *in_text => taken = 2,
            '"' => {
                *in_text = !*in_text;
                blank = false;
            }
            '/' if !*in_text && chars.get(at + 1) == Some(&'/') => {
                taken = chars.len() - at;
                blank = true;
            }
            '\'' if !*in_text => {
                let closing = if chars.get(at + 1) == Some(&'\\') {
                    chars
                        .get(at + 3..)
                        .and_then(|rest| rest.iter().position(|character| *character == '\''))
                        .map(|end| at + 3 + end)
                } else {
                    Some(at + 2).filter(|closing| chars.get(*closing) == Some(&'\''))
                };
                if let Some(closing) = closing {
                    taken = closing + 1 - at;
                    blank = true;
                }
            }
            _ => {}
        }
        for character in &chars[at..(at + taken).min(chars.len())] {
            if blank {
                code.push_str(&" ".repeat(character.len_utf8()));
            } else {
                code.push(*character);
            }
        }
        at += taken;
    }
    code
}

/// Every line of `source` that holds the text `dropped`, except a line that is only a `//`
/// comment, each with the function it stands in, sorted: the function whose header or body holds
/// the text, empty outside one. A function is found by `fn` and its name, and its body by counting
/// the braces outside strings and character literals, so a function written inside another
/// leaves the lines after it in the outer one. The scan reads the text of one file: it finds a
/// write that spells the word, in whatever form, and not one that does not, such as a write of the
/// whole engine, a method that a macro makes, or a module in another file.
fn lines_naming_the_dropped_count(source: &str) -> Vec<(String, String)> {
    let mut depth = 0_usize;
    let mut nesting = 0_usize;
    let mut bodies: Vec<(String, usize)> = Vec::new();
    let mut header: Option<String> = None;
    let mut in_text = false;
    let mut found = Vec::new();
    for line in source.lines() {
        let trimmed = line.trim();
        if !in_text && trimmed.starts_with("//") {
            continue;
        }
        let code = without_literals(trimmed, &mut in_text);
        if let Some(name) = function_opened_by(&code) {
            header = Some(name);
        }
        let mut inside = None;
        for (at, character) in code.char_indices() {
            if inside.is_none() && trimmed.as_bytes()[at..].starts_with(b"dropped") {
                inside = Some(
                    header
                        .clone()
                        .or_else(|| bodies.last().map(|(name, _)| name.clone()))
                        .unwrap_or_default(),
                );
            }
            match character {
                '{' => {
                    depth += 1;
                    if let Some(name) = header.take() {
                        bodies.push((name, depth));
                    }
                }
                '}' => {
                    if bodies.last().is_some_and(|(_, opened)| *opened == depth) {
                        bodies.pop();
                    }
                    depth = depth.saturating_sub(1);
                }
                '(' | '[' => nesting += 1,
                ')' | ']' => nesting = nesting.saturating_sub(1),
                ';' if nesting == 0 => header = None,
                _ => {}
            }
        }
        if let Some(inside) = inside {
            found.push((inside, trimmed.to_owned()));
        }
    }
    found.sort();
    found
}

/// The lines of the engine that name the dropped count: its field and its start, the reader, the
/// restore of a stored count, the one write inside `drop_item`, and the field of what a store reads
/// back.
fn the_lines_that_name_the_dropped_count() -> Vec<(String, String)> {
    let mut known: Vec<(String, String)> = [
        ("", "dropped: u64,"),
        ("new", "dropped: 0,"),
        ("dropped", "pub const fn dropped(&self) -> u64 {"),
        ("dropped", "self.dropped"),
        ("install", "self.dropped = restored.dropped;"),
        (
            "drop_item",
            "self.dropped = self.dropped.saturating_add(1);",
        ),
        ("", "pub(crate) dropped: u64,"),
    ]
    .into_iter()
    .map(|(inside, line)| (inside.to_owned(), line.to_owned()))
    .collect();
    known.sort();
    known
}

/// Letting go of an item for want of room is one function of the engine, and the count of what has
/// been let go of is written there, and where a stored count is restored, and nowhere else in the
/// file. The scan reads the whole of `engine.rs` and is closed over the lines of that file: every
/// line that is not a comment and names the count is one of the known lines, each in the function
/// it stands in today, so a write of any other form, or the known write in another function, fails
/// it, and so does a known line that is missing. It shows where the count is named, not how often
/// a line runs.
#[test]
fn the_dropped_count_rises_only_inside_drop_item() {
    assert_eq!(
        lines_naming_the_dropped_count(include_str!("../src/engine.rs")),
        the_lines_that_name_the_dropped_count(),
        "the count is named in no other line, and written in no other function than drop_item"
    );
}

/// The scan of the dropped count refuses each other form of write: the engine with one added, or
/// with its own write changed or moved, no longer reads as the known lines. A brace in a string
/// or a character, and a comment that ends a line, do not change where a function ends or begins.
#[test]
fn the_scan_of_the_dropped_count_refuses_every_other_form_of_write() {
    let source = include_str!("../src/engine.rs");
    let known = the_lines_that_name_the_dropped_count();
    assert_eq!(
        lines_naming_the_dropped_count(source),
        known,
        "the scan accepts the engine as it stands"
    );
    let write = "self.dropped = self.dropped.saturating_add(1);";
    let with = |base: &str, body: &str| format!("{base}\nimpl Engine {{\n{body}\n}}\n");
    let variants = [
        (
            "a stored count raised by one",
            source.replace(
                "self.dropped = restored.dropped;",
                "self.dropped = restored.dropped + 1;",
            ),
        ),
        (
            "a second write inside drop_item",
            source.replace(write, &format!("{write}\n        self.dropped += 1;")),
        ),
        (
            "a subtraction in a function of another visibility",
            with(
                source,
                "    pub(super) fn bump(&mut self) {\n        self.dropped -= 1;\n    }",
            ),
        ),
        (
            "a product in an async function",
            with(
                source,
                "    async fn bump(&mut self) {\n        self.dropped *= 2;\n    }",
            ),
        ),
        (
            "an assignment in an unsafe function",
            with(
                source,
                "    unsafe fn bump(&mut self) {\n        self.dropped = 0;\n    }",
            ),
        ),
        (
            "an assignment broken after the sign",
            with(
                source,
                "    fn bump(&mut self) {\n        self.dropped =\n            0;\n    }",
            ),
        ),
        (
            "an alias",
            with(
                source,
                "    fn bump(&mut self) {\n        let count = &mut self.dropped;\n        *count = 0;\n    }",
            ),
        ),
        (
            "a replacement",
            with(
                source,
                "    fn bump(&mut self) {\n        std::mem::replace(&mut self.dropped, 0);\n    }",
            ),
        ),
        (
            "a helper that names the count",
            with(
                source,
                "    fn raise_dropped(&mut self) {\n        self.bump();\n    }",
            ),
        ),
        (
            "the write moved to another function",
            with(
                &source.replace(write, ""),
                &format!("    fn elsewhere(&mut self) {{\n        {write}\n    }}"),
            ),
        ),
        (
            "the write moved after a nested function of the name drop_item",
            source.replace(write, "").replace(
                "self.dropped = restored.dropped;",
                &format!(
                    "self.dropped = restored.dropped;\n        fn drop_item() {{}}\n        drop_item();\n        {write}"
                ),
            ),
        ),
    ];
    for (form, changed) in variants {
        assert_ne!(changed, source, "{form} changes the source");
        assert_ne!(
            lines_naming_the_dropped_count(&changed),
            known,
            "the scan refuses {form}"
        );
    }

    // Text that holds a brace or the word `fn` and is not code leaves the write where it is.
    let text = source.replace(
        write,
        &format!(
            "let _ = (\"}}\", '{{');\n        let _ = 0; // fn elsewhere() {{\n        {write}"
        ),
    );
    assert_ne!(text, source, "the lines of text change the source");
    assert_eq!(
        lines_naming_the_dropped_count(&text),
        known,
        "a brace in a string or a character, and a comment that ends a line, are not code"
    );
}
