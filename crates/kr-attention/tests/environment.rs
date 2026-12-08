//! The environment feature store: one inbox across every session, what one caller may see of it,
//! acknowledgement by revision, timers that wait for their origin to be read, sessions whose live
//! conditions end with them, the workflow journal's alerts, content fingerprints, recovery of a
//! source that ran ahead, actions answered from their records, and a store that reopens exactly as
//! it was written.

use kr_attention::engine::{Item, Text};
use kr_attention::event::{ApplicationNotice, EventCursor, EventKind, Fingerprint, SourceEvent};
use kr_attention::host::{ActionKey, Answer, Mutation, Performed};
use kr_attention::{
    Attention, Claimant, Content, DeviceScope, HostReading, Liveness, Origin, Outcome, Viewer,
};
use kr_protocol::attention::{
    AttentionAutomationSubject, AttentionItem, AttentionItemRevision, AttentionKey, AttentionLevel,
    AttentionReadParams, AttentionRouting, AttentionRule, AttentionSource, DEDUPLICATION_WINDOW_MS,
    IDLE_REMINDER_MS, QuietHours, ReviewSubject,
};
use kr_protocol::identity::{ProcessStartIdentity, ProcessStartSource};
use kr_protocol::ids::{
    ActorId, AgentTurnId, ApprovalRequestId, GrantId, PluginId, QuestionId, SessionId, WorkflowId,
    WorkflowRunId,
};
use kr_protocol::scalars::{Nullable, TimestampMs, U64, Uuid};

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

fn grant(byte: u8) -> GrantId {
    GrantId::new(Uuid::from_bytes([byte; 16]))
}

fn boot() -> kr_attention::time::BootMark {
    kr_attention::time::BootMark::from_bytes([7; 16])
}

fn reading(continuous_ms: u64) -> HostReading {
    HostReading::new(boot(), continuous_ms, NOON + continuous_ms, true)
}

fn unknown(_: &ProcessStartIdentity) -> Liveness {
    Liveness::Unknown
}

fn opener() -> Claimant<'static> {
    Claimant::new(
        ProcessStartIdentity::new(1, ProcessStartSource::LinuxProcStat, 1_001),
        &unknown,
    )
}

fn engine() -> Attention {
    Attention::in_memory(reading(0), &opener()).expect("an in-memory feature store")
}

fn all_read(_: &Origin) -> Option<u64> {
    Some(u64::MAX)
}

fn fingerprint(text: &str) -> Fingerprint {
    use sha2::Digest as _;
    Fingerprint::from_bytes(sha2::Sha256::digest(text.as_bytes()).into())
}

fn in_session(
    session_id: SessionId,
    source: AttentionSource,
    sequence: u64,
    at_ms: u64,
    kind: EventKind,
) -> SourceEvent {
    SourceEvent::new(
        EventCursor::in_session(session_id, source, sequence),
        TimestampMs::new(NOON + at_ms),
        kind,
    )
}

fn pending(session_id: SessionId, sequence: u64, at_ms: u64, id: QuestionId) -> SourceEvent {
    in_session(
        session_id,
        AttentionSource::Questions,
        sequence,
        at_ms,
        EventKind::QuestionPending {
            question_id: id,
            session_id,
            verified: true,
            pending_since_ms: TimestampMs::new(NOON + at_ms),
            pending_since_anchor: Some(kr_attention::time::Anchor::new(boot(), at_ms)),
            summary: "which branch?".to_owned(),
        },
    )
}

fn answered(session_id: SessionId, sequence: u64, at_ms: u64, id: QuestionId) -> SourceEvent {
    in_session(
        session_id,
        AttentionSource::Questions,
        sequence,
        at_ms,
        EventKind::QuestionResolved {
            question_id: id,
            session_id,
            answered: true,
        },
    )
}

fn approval(session_id: SessionId, sequence: u64, request: &str) -> SourceEvent {
    in_session(
        session_id,
        AttentionSource::Receipts,
        sequence,
        1_000,
        EventKind::ApprovalRequested {
            request_id: ApprovalRequestId::new(request).expect("an identifier"),
            session_id,
            summary: "write /etc/hosts".to_owned(),
        },
    )
}

fn approval_resolved(session_id: SessionId, sequence: u64, request: &str) -> SourceEvent {
    in_session(
        session_id,
        AttentionSource::Receipts,
        sequence,
        2_000,
        EventKind::ApprovalResolved {
            request_id: ApprovalRequestId::new(request).expect("an identifier"),
            session_id,
        },
    )
}

fn notice(
    session_id: SessionId,
    sequence: u64,
    at_ms: u64,
    body: &str,
    fingerprint: Option<Fingerprint>,
) -> SourceEvent {
    in_session(
        session_id,
        AttentionSource::HostEvents,
        sequence,
        at_ms,
        EventKind::ApplicationNotice {
            session_id,
            notice: ApplicationNotice {
                id: None,
                title: None,
                body: body.to_owned(),
                lease_held: false,
                fingerprint,
            },
        },
    )
}

fn turn(session_id: SessionId, sequence: u64, name: &str) -> SourceEvent {
    in_session(
        session_id,
        AttentionSource::Semantic,
        sequence,
        3_000,
        EventKind::TurnCompleted {
            session_id,
            turn_id: AgentTurnId::new(name).expect("an identifier"),
            version: 1,
            change_set: None,
            summary: "rewrote the parser".to_owned(),
        },
    )
}

fn workflow(byte: u8, revision: u64) -> AttentionAutomationSubject {
    AttentionAutomationSubject::Workflow {
        workflow_id: WorkflowId::new(Uuid::from_bytes([byte; 16])),
        revision: U64::new(revision),
    }
}

fn paused(
    sequence: u64,
    subject: AttentionAutomationSubject,
    under: Option<GrantId>,
) -> SourceEvent {
    SourceEvent::new(
        EventCursor::new(AttentionSource::Automation, sequence),
        TimestampMs::new(NOON + 4_000),
        EventKind::AutomationPaused {
            subject,
            reason: "max_concurrent_runs".to_owned(),
            grant_id: under,
        },
    )
}

fn resumed(sequence: u64, subject: AttentionAutomationSubject) -> SourceEvent {
    SourceEvent::new(
        EventCursor::new(AttentionSource::Automation, sequence),
        TimestampMs::new(NOON + 5_000),
        EventKind::AutomationResumed { subject },
    )
}

fn automation_notice(
    sequence: u64,
    run_id: WorkflowRunId,
    node_id: &str,
    summary: &str,
    under: Option<GrantId>,
) -> SourceEvent {
    SourceEvent::new(
        EventCursor::new(AttentionSource::Automation, sequence),
        TimestampMs::new(NOON + 6_000),
        EventKind::AutomationNotice {
            run_id,
            node_id: node_id.to_owned(),
            subject: workflow(1, 2),
            summary: summary.to_owned(),
            grant_id: under,
        },
    )
}

fn owner_inbox(attention: &Attention) -> Vec<AttentionItem> {
    attention
        .inbox(&actor("local:501"), &Viewer::Owner, true)
        .expect("the store is this owner's")
}

fn page(session_id: Option<SessionId>) -> AttentionReadParams {
    AttentionReadParams {
        session_id: Nullable(session_id),
        include_acknowledged: true,
        max_items: U64::new(50),
        after: Nullable::null(),
    }
}

fn raised(outcomes: &[Outcome]) -> Vec<AttentionRule> {
    outcomes
        .iter()
        .filter_map(|outcome| match outcome {
            Outcome::Raised { rule, .. } => Some(*rule),
            _ => None,
        })
        .collect()
}

fn feed(attention: &mut Attention, events: &[SourceEvent], at: u64) {
    for event in events {
        attention
            .apply(event, reading(at))
            .expect("the store records the decision");
    }
}

fn at_revision(attention: &Attention, key: &AttentionKey) -> AttentionItemRevision {
    AttentionItemRevision {
        key: key.clone(),
        revision: U64::new(
            attention
                .engine()
                .expect("the store is this owner's")
                .item(key)
                .expect("the item is held")
                .revision,
        ),
    }
}

// ----- One inbox across sessions -----------------------------------------------------------

/// KR-REQ-18.01: one attention inbox across every session of the environment, narrowed to one
/// session on request.
#[test]
fn one_inbox_holds_every_session_and_a_filter_narrows_it() {
    let mut attention = engine();
    feed(
        &mut attention,
        &[
            pending(session(1), 1, 0, question(1)),
            pending(session(2), 1, 0, question(2)),
        ],
        0,
    );
    let items = owner_inbox(&attention);
    assert_eq!(
        items.len(),
        2,
        "both sessions' requests are in the one inbox"
    );
    let sessions: Vec<_> = items.iter().map(|item| item.session_id.0).collect();
    assert!(sessions.contains(&Some(session(1))) && sessions.contains(&Some(session(2))));

    let narrowed = attention
        .read(
            &actor("local:501"),
            &Viewer::Owner,
            &page(Some(session(2))),
            reading(0),
            Content::Whole,
        )
        .expect("the page is served");
    assert_eq!(narrowed.result.items.len(), 1);
    assert_eq!(
        narrowed.result.items[0].session_id,
        Nullable::some(session(2))
    );
}

/// An upstream request identifier is the connector's own, so two sessions can use the same one.
#[test]
fn one_upstream_approval_identifier_in_two_sessions_is_two_items() {
    let mut attention = engine();
    feed(
        &mut attention,
        &[
            approval(session(1), 1, "req-1"),
            approval(session(2), 1, "req-1"),
        ],
        0,
    );
    assert_eq!(owner_inbox(&attention).len(), 2, "two requests, two items");
    feed(
        &mut attention,
        &[approval_resolved(session(1), 2, "req-1")],
        1_000,
    );
    let left = owner_inbox(&attention);
    assert_eq!(
        left.len(),
        1,
        "resolving one session's request leaves the other's"
    );
    assert_eq!(left[0].session_id, Nullable::some(session(2)));
}

/// KR-REQ-24.11: a gap is recorded against the origin that lost the range, and only that origin's
/// unresolved items become uncertain.
#[test]
fn a_gap_is_uncertain_only_in_the_origin_that_lost_it() {
    let mut attention = engine();
    feed(
        &mut attention,
        &[
            pending(session(1), 1, 0, question(1)),
            pending(session(2), 1, 0, question(2)),
            // Session one's ledger jumps from one to five: three records went.
            pending(session(1), 5, 0, question(3)),
        ],
        0,
    );
    let gaps = attention.gaps().expect("the store is this owner's");
    assert_eq!(gaps.len(), 1);
    assert_eq!(gaps[0].session_id, Nullable::some(session(1)));
    assert_eq!(gaps[0].from_sequence, U64::new(2));
    assert_eq!(gaps[0].to_sequence, Nullable::some(U64::new(5)));
    for item in owner_inbox(&attention) {
        if item.session_id.0 == Some(session(2)) {
            assert!(!item.uncertain, "another session's items are not touched");
        }
    }
    assert!(
        owner_inbox(&attention)
            .iter()
            .any(|item| item.session_id.0 == Some(session(1)) && item.uncertain),
        "the item the missing range could have resolved says the host cannot tell"
    );
}

// ----- What one caller may see ---------------------------------------------------------------

/// KR-REQ-23.45: a paired device sees what its grant admits: its sessions with `session.view`,
/// the automation items of workflows acting under its own grant with `automation.manage`, and the
/// environment's own items only with `host.manage`. A continuation or a gap outside that scope is
/// answered as if it did not exist.
#[test]
fn a_device_sees_what_its_grant_admits_and_nothing_else() {
    let mut attention = engine();
    feed(
        &mut attention,
        &[
            pending(session(1), 1, 0, question(1)),
            pending(session(2), 1, 0, question(2)),
            // Session two loses a range, which is something about session two.
            pending(session(2), 4, 0, question(3)),
            // A record of session two's that names session one is still session two's record, and
            // its text is read from session two.
            in_session(
                session(2),
                AttentionSource::HostEvents,
                1,
                0,
                EventKind::AdapterFailed {
                    plugin_id: PluginId::new("git").expect("an identifier"),
                    session_id: Some(session(1)),
                    detail: "the index is locked".to_owned(),
                },
            ),
            paused(3, workflow(1, 1), Some(grant(1))),
            paused(8, workflow(2, 1), Some(grant(2))),
            paused(9, workflow(3, 1), None),
            SourceEvent::new(
                EventCursor::new(AttentionSource::Receipts, 1),
                TimestampMs::new(NOON),
                EventKind::HostContactLost {
                    detail: "the relay closed".to_owned(),
                },
            ),
        ],
        0,
    );
    assert_eq!(
        owner_inbox(&attention).len(),
        8,
        "the owner sees everything"
    );

    let admits_one = |candidate: SessionId| candidate == session(1);
    let device = Viewer::Device(DeviceScope {
        grant_id: grant(1),
        session_view: true,
        automation_manage: true,
        host_manage: false,
        items_readable: false,
        admits_session: &admits_one,
        history_from_ms: 0,
        change_set_floor: &|_| None,
        change_set_holds: &|_, _| false,
    });
    let seen = attention
        .read(
            &actor("device:phone"),
            &device,
            &page(None),
            reading(0),
            Content::Narrowed,
        )
        .expect("the page is served");
    assert_eq!(
        seen.result.items.len(),
        2,
        "its session's item and its own workflow's"
    );
    assert!(
        seen.result
            .items
            .iter()
            .any(|item| item.session_id.0 == Some(session(1)))
    );
    assert!(
        seen.result
            .items
            .iter()
            .any(|item| item.automation.0 == Some(workflow(1, 1)))
    );
    assert!(
        seen.result.gaps.is_empty(),
        "a gap in a session it may not see is not shown"
    );

    // A key it may not see is not one a page can continue after, and says nothing more.
    let hidden = owner_inbox(&attention)
        .into_iter()
        .find(|item| item.session_id.0 == Some(session(2)))
        .expect("session two's item");
    let continued = attention.read(
        &actor("device:phone"),
        &device,
        &AttentionReadParams {
            after: Nullable::some(hidden.key.clone()),
            ..page(None)
        },
        reading(0),
        Content::Narrowed,
    );
    assert!(matches!(
        continued,
        Err(kr_attention::Error::UnknownContinuation { .. })
    ));

    // Without the rights, nothing of either kind.
    let viewer_only = Viewer::Device(DeviceScope {
        grant_id: grant(1),
        session_view: false,
        automation_manage: false,
        host_manage: true,
        items_readable: false,
        admits_session: &admits_one,
        history_from_ms: 0,
        change_set_floor: &|_| None,
        change_set_holds: &|_, _| false,
    });
    let host_only = attention
        .inbox(&actor("device:phone"), &viewer_only, true)
        .expect("the store is this owner's");
    assert_eq!(host_only.len(), 1, "only the environment's own item");
    assert_eq!(host_only[0].rule, AttentionRule::HostContactLost);

    // A device that may see both sessions sees what session two raised about session one.
    let admits_both = |candidate: SessionId| candidate == session(1) || candidate == session(2);
    let both = Viewer::Device(DeviceScope {
        grant_id: grant(1),
        session_view: true,
        automation_manage: false,
        host_manage: false,
        items_readable: false,
        admits_session: &admits_both,
        history_from_ms: 0,
        change_set_floor: &|_| None,
        change_set_holds: &|_, _| false,
    });
    let across = attention
        .inbox(&actor("device:phone"), &both, true)
        .expect("the store is this owner's");
    assert!(
        across
            .iter()
            .any(|item| item.rule == AttentionRule::AdapterFailed
                && item.session_id.0 == Some(session(1)))
    );

    // The workflow journal's own words are the host's, and a caller that is served no session text
    // is still served them.
    let automation = seen
        .result
        .items
        .iter()
        .find(|item| item.rule == AttentionRule::AutomationPaused)
        .expect("its workflow's item");
    assert!(automation.summary.is_present());
    assert!(
        seen.texts.is_empty(),
        "no session text is pointed at for a narrowed caller"
    );
}

/// KR-REQ-23.45: the same scope bounds review state and acknowledgement. A device is shown the review
/// work of the sessions it may see, cannot continue a page after a subject outside them, is told a
/// subject outside them does not exist, and acknowledging an item outside them records nothing and
/// says nothing about it, whatever revision it names.
#[test]
fn review_state_and_acknowledgement_keep_to_the_same_scope() {
    let mut attention = engine();
    feed(
        &mut attention,
        &[turn(session(1), 1, "turn-1"), turn(session(2), 1, "turn-2")],
        0,
    );
    let admits_one = |candidate: SessionId| candidate == session(1);
    let device = Viewer::Device(DeviceScope {
        grant_id: grant(1),
        session_view: true,
        automation_manage: false,
        host_manage: false,
        items_readable: false,
        admits_session: &admits_one,
        history_from_ms: 0,
        change_set_floor: &|_| None,
        change_set_holds: &|_, _| false,
    });
    let phone = actor("device:phone");

    let (states, more) = attention
        .review_states(&phone, &device, None, None, 50)
        .expect("the page is served");
    assert!(!more);
    assert_eq!(states.len(), 1, "only its own session's review work");
    assert_eq!(
        kr_attention::review::subject_session(&states[0].subject),
        session(1)
    );

    let hidden = ReviewSubject::CompletedTurn {
        session_id: session(2),
        turn_id: AgentTurnId::new("turn-2").expect("an identifier"),
    };
    assert!(
        attention
            .review_state(&phone, &Viewer::Owner, &hidden)
            .expect("the store is this owner's")
            .is_some(),
        "the owner sees it"
    );
    assert_eq!(
        attention
            .review_state(&phone, &device, &hidden)
            .expect("the store is this owner's"),
        None,
        "the device is answered as if it did not exist"
    );
    assert!(matches!(
        attention.review_states(&phone, &device, None, Some(&hidden), 50),
        Err(kr_attention::Error::UnknownContinuation { .. })
    ));
    assert!(matches!(
        attention.acknowledge_review(&phone, &device, &hidden, 1, reading(0)),
        Err(kr_attention::Error::UnknownReviewSubject { .. })
    ));

    let item = owner_inbox(&attention)
        .into_iter()
        .find(|item| item.session_id.0 == Some(session(2)))
        .expect("session two's review item");
    for revision in [item.revision.get(), item.revision.get() + 10] {
        let answer = attention
            .acknowledge(
                &phone,
                &device,
                &[AttentionItemRevision {
                    key: item.key.clone(),
                    revision: U64::new(revision),
                }],
                reading(0),
            )
            .expect("the store records the request");
        assert!(answer.acknowledged.is_empty());
        assert_eq!(answer.stale, vec![item.key.clone()]);
        assert_eq!(answer.revision.get(), 0, "and nothing was recorded");
    }
}

// ----- Acknowledgement by revision ---------------------------------------------------------

/// KR-REQ-23.45: an acknowledgement covers the revision it names and no later one, records nothing
/// for a stale revision, refuses a revision the host never handed out, and affects only the actor
/// that made it.
#[test]
fn an_acknowledgement_covers_the_revision_it_names_and_no_later_one() {
    let mut attention = engine();
    let first = notice(
        session(1),
        1,
        0,
        "build finished",
        Some(fingerprint("build finished")),
    );
    feed(&mut attention, &[first], 0);
    let key = owner_inbox(&attention)[0].key.clone();
    let seen = at_revision(&attention, &key);

    let phone = actor("device:phone");
    let done = attention
        .acknowledge(
            &phone,
            &Viewer::Owner,
            std::slice::from_ref(&seen),
            reading(1_000),
        )
        .expect("the store records the acknowledgement");
    assert_eq!(done.acknowledged, vec![key.clone()]);
    assert!(done.stale.is_empty());
    let revision_after_first = done.revision;

    // The same condition again, past its window: a new occurrence nobody has seen.
    let again = notice(
        session(1),
        2,
        0,
        "build finished",
        Some(fingerprint("build finished")),
    );
    feed(&mut attention, &[again], DEDUPLICATION_WINDOW_MS + 5_000);
    let outstanding = attention
        .inbox(&phone, &Viewer::Owner, false)
        .expect("the store is this owner's");
    assert_eq!(
        outstanding.len(),
        1,
        "a later occurrence is outstanding again"
    );
    assert!(outstanding[0].revision.get() > seen.revision.get());

    // Naming the old revision records nothing and says so.
    let stale = attention
        .acknowledge(&phone, &Viewer::Owner, &[seen], reading(70_000))
        .expect("a stale acknowledgement is answered");
    assert!(stale.acknowledged.is_empty());
    assert_eq!(stale.stale, vec![key.clone()]);
    assert_eq!(
        attention
            .inbox(&phone, &Viewer::Owner, false)
            .expect("the store is this owner's")
            .len(),
        1,
        "still outstanding"
    );

    // A revision past the item's own is one the host never handed out: the whole request is
    // refused and nothing about it is written.
    let current = at_revision(&attention, &key);
    let ahead = AttentionItemRevision {
        key: key.clone(),
        revision: U64::new(current.revision.get() + 100),
    };
    let before = attention
        .revision(&phone)
        .expect("the store is this owner's");
    assert!(matches!(
        attention.acknowledge(
            &phone,
            &Viewer::Owner,
            &[current.clone(), ahead],
            reading(71_000)
        ),
        Err(kr_attention::Error::RevisionAhead { .. })
    ));
    assert_eq!(
        attention
            .revision(&phone)
            .expect("the store is this owner's"),
        before,
        "nothing was recorded"
    );
    assert_eq!(
        before,
        revision_after_first.get(),
        "the stale request moved nothing either"
    );

    // Another actor's view is its own.
    assert_eq!(
        attention
            .inbox(&actor("local:501"), &Viewer::Owner, false)
            .expect("the store is this owner's")
            .len(),
        1
    );
}

/// A condition that ends and comes back is new work, even for an actor that acknowledged the first.
#[test]
fn a_condition_that_ends_and_returns_is_outstanding_again() {
    let mut attention = engine();
    feed(&mut attention, &[approval(session(1), 1, "req-1")], 0);
    let key = owner_inbox(&attention)[0].key.clone();
    let seen = at_revision(&attention, &key);
    attention
        .acknowledge(
            &actor("device:phone"),
            &Viewer::Owner,
            std::slice::from_ref(&seen),
            reading(0),
        )
        .expect("the store records the acknowledgement");
    feed(
        &mut attention,
        &[
            approval_resolved(session(1), 2, "req-1"),
            approval(session(1), 3, "req-1"),
        ],
        1_000,
    );
    let back = attention
        .inbox(&actor("device:phone"), &Viewer::Owner, false)
        .expect("the store is this owner's");
    assert_eq!(back.len(), 1, "the returned condition is outstanding");
    assert_eq!(back[0].key, key, "under the same key");
    assert!(
        back[0].revision.get() > seen.revision.get(),
        "at a later revision"
    );
}

// ----- Timers wait for their origin ----------------------------------------------------------

/// KR-REQ-25.03: a reminder is decided only against an origin the host has read up to the moment
/// it fell due.
#[test]
fn a_reminder_waits_for_its_origin_to_be_read_to_the_end() {
    let mut attention = engine();
    feed(&mut attention, &[pending(session(1), 1, 0, question(1))], 0);
    let due = IDLE_REMINDER_MS + 1;

    let nothing_read = |_: &Origin| None;
    let outcomes = attention
        .tick(reading(due), &nothing_read)
        .expect("the store records the decision");
    assert!(raised(&outcomes).is_empty(), "no certificate, no reminder");

    let read_before_due = |_: &Origin| Some(IDLE_REMINDER_MS - 1);
    let outcomes = attention
        .tick(reading(due), &read_before_due)
        .expect("the store records the decision");
    assert!(
        raised(&outcomes).is_empty(),
        "a page read before the reminder fell due cannot decide it"
    );

    let read_after_due = |_: &Origin| Some(due);
    let outcomes = attention
        .tick(reading(due), &read_after_due)
        .expect("the store records the decision");
    assert_eq!(raised(&outcomes), vec![AttentionRule::InputIdleReminder]);
}

/// KR-REQ-25.03: an answer on a page the host has not read yet never becomes a reminder.
#[test]
fn an_answer_on_a_page_not_yet_read_never_becomes_a_reminder() {
    let mut attention = engine();
    attention
        .rebuild(&[pending(session(1), 1, 0, question(1))], reading(0))
        .expect("the store records the page");
    // The first page stopped short: the host cannot say it has read everything.
    let nothing_read = |_: &Origin| None;
    let outcomes = attention
        .tick(reading(IDLE_REMINDER_MS * 2), &nothing_read)
        .expect("the store records the decision");
    assert!(raised(&outcomes).is_empty());
    // The next page carries the answer, and then the origin is read to the end.
    attention
        .rebuild(
            &[answered(session(1), 2, 1_000, question(1))],
            reading(IDLE_REMINDER_MS * 2),
        )
        .expect("the store records the page");
    let outcomes = attention
        .tick(reading(IDLE_REMINDER_MS * 2), &all_read)
        .expect("the store records the decision");
    assert!(
        raised(&outcomes).is_empty(),
        "the request was answered, so nothing is owed"
    );
    assert!(owner_inbox(&attention).is_empty());
}

/// KR-REQ-25.03: a page the host reads late is decided at the moment it certifies. A request read
/// long after it began is not reminded about while its answer may be on the next page, and a store
/// reopened in between decides the same.
#[test]
fn a_late_page_decides_its_reminder_at_the_moment_it_certifies() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    let mut attention =
        Attention::open(&path, reading(0), &opener()).expect("the feature store opens");
    // A request pending since 0, on a page the host reads at 400 seconds.
    attention
        .rebuild(&[pending(session(1), 1, 0, question(1))], reading(400_000))
        .expect("the store records the page");
    let before_due = |_: &Origin| Some(IDLE_REMINDER_MS - 1);
    let outcomes = attention
        .tick(reading(400_000), &before_due)
        .expect("the store records the decision");
    assert!(
        raised(&outcomes).is_empty(),
        "at the moment the page certifies, the request had waited less than the interval"
    );

    drop(attention);
    let mut attention =
        Attention::open(&path, reading(400_000), &opener()).expect("the feature store opens");
    let outcomes = attention
        .tick(reading(400_000), &before_due)
        .expect("the store records the decision");
    assert!(raised(&outcomes).is_empty(), "and the same after a reopen");

    // The next page carries the answer, and nothing is owed.
    attention
        .rebuild(
            &[answered(session(1), 2, 350_000, question(1))],
            reading(400_000),
        )
        .expect("the store records the page");
    let outcomes = attention
        .tick(reading(400_000), &all_read)
        .expect("the store records the decision");
    assert!(raised(&outcomes).is_empty());
    assert!(
        owner_inbox(&attention)
            .iter()
            .all(|item| item.rule != AttentionRule::InputIdleReminder)
    );
}

/// KR-REQ-25.03: a request's record decides whose reading its reminder waits for and whose text
/// the reminder carries; the session it names stays the one it is about, and a device needs both.
#[test]
fn a_reminder_belongs_to_the_session_whose_record_raised_it() {
    let mut attention = engine();
    // Session one's record of a request that names session two.
    feed(
        &mut attention,
        &[in_session(
            session(1),
            AttentionSource::Questions,
            1,
            0,
            EventKind::QuestionPending {
                question_id: question(1),
                session_id: session(2),
                verified: true,
                pending_since_ms: TimestampMs::new(NOON),
                pending_since_anchor: Some(kr_attention::time::Anchor::new(boot(), 0)),
                summary: "which branch?".to_owned(),
            },
        )],
        0,
    );
    assert_eq!(
        attention
            .next_deadline_of(&Origin::Session(session(2)), reading(0))
            .expect("the store is this owner's"),
        None,
        "nothing of session two's is waiting on time"
    );
    let due = IDLE_REMINDER_MS + 1;
    let only_two = |origin: &Origin| (*origin == Origin::Session(session(2))).then_some(u64::MAX);
    let outcomes = attention
        .tick(reading(due), &only_two)
        .expect("the store records the decision");
    assert!(
        raised(&outcomes).is_empty(),
        "the named session's reading decides nothing"
    );
    let only_one = |origin: &Origin| (*origin == Origin::Session(session(1))).then_some(u64::MAX);
    let outcomes = attention
        .tick(reading(due), &only_one)
        .expect("the store records the decision");
    assert_eq!(raised(&outcomes), vec![AttentionRule::InputIdleReminder]);
    let reminder = attention
        .engine()
        .expect("the store is this owner's")
        .items()
        .find(|item| item.rule == AttentionRule::InputIdleReminder)
        .cloned()
        .expect("the reminder");
    assert_eq!(reminder.origin, Origin::Session(session(1)));
    assert_eq!(reminder.session_id, Some(session(2)));
    assert_eq!(
        reminder.text.record().map(|record| record.origin),
        Some(Origin::Session(session(1)))
    );
    let admits_two = |candidate: SessionId| candidate == session(2);
    let device = Viewer::Device(DeviceScope {
        grant_id: grant(1),
        session_view: true,
        automation_manage: false,
        host_manage: false,
        items_readable: false,
        admits_session: &admits_two,
        history_from_ms: 0,
        change_set_floor: &|_| None,
        change_set_holds: &|_, _| false,
    });
    assert!(
        attention
            .inbox(&actor("device:phone"), &device, true)
            .expect("the store is this owner's")
            .is_empty(),
        "a device that sees only the named session sees neither the request nor its reminder"
    );
}

/// Two origins read to different points: each is decided against its own.
#[test]
fn unequal_backlogs_decide_only_the_origin_that_is_read() {
    let mut attention = engine();
    feed(
        &mut attention,
        &[
            pending(session(1), 1, 0, question(1)),
            pending(session(2), 1, 0, question(2)),
        ],
        0,
    );
    let only_one = |origin: &Origin| (*origin == Origin::Session(session(1))).then_some(u64::MAX);
    let outcomes = attention
        .tick(reading(IDLE_REMINDER_MS + 1), &only_one)
        .expect("the store records the decision");
    assert_eq!(raised(&outcomes), vec![AttentionRule::InputIdleReminder]);
    let reminders: Vec<_> = owner_inbox(&attention)
        .into_iter()
        .filter(|item| item.rule == AttentionRule::InputIdleReminder)
        .collect();
    assert_eq!(reminders.len(), 1);
    assert_eq!(reminders[0].session_id, Nullable::some(session(1)));
}

// ----- A device's history ---------------------------------------------------------------------

/// KR-REQ-10.49 and KR-REQ-25.01: earlier history is opt-in. A device is shown an item that was
/// first seen at or after the moment its grant's history reaches back to, and a reminder is dated
/// by the question it is about: a question asked before that moment is not a future event because
/// a reminder about it fires after it. The owner is shown every item, and a device that names an
/// item it is not shown is told it is stale.
#[test]
fn a_device_is_shown_what_was_first_seen_at_or_after_its_history_and_a_reminder_by_its_question() {
    let mut attention = engine();
    feed(&mut attention, &[pending(session(1), 1, 0, question(1))], 0);
    feed(
        &mut attention,
        &[pending(session(1), 2, 10_000, question(2))],
        10_000,
    );
    let due = IDLE_REMINDER_MS + 1;
    let outcomes = attention
        .tick(reading(due), &all_read)
        .expect("the store records the decision");
    assert_eq!(raised(&outcomes), vec![AttentionRule::InputIdleReminder]);
    assert_eq!(
        owner_inbox(&attention).len(),
        3,
        "two questions and a reminder"
    );

    let admits_one = |candidate: SessionId| candidate == session(1);
    let device = |history_from_ms: u64| {
        Viewer::Device(DeviceScope {
            grant_id: grant(1),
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
    let first_seen = |viewer: &Viewer<'_>| -> Vec<u64> {
        attention
            .inbox(&actor("device:phone"), viewer, true)
            .expect("the store is this owner's")
            .iter()
            .map(|item| item.first_seen_ms.get())
            .collect()
    };

    assert_eq!(
        first_seen(&device(NOON)),
        vec![NOON, NOON + 10_000, NOON + due],
        "a history that reaches back to the first question is shown all three"
    );
    assert_eq!(
        first_seen(&device(NOON + 5_000)),
        vec![NOON + 10_000],
        "the first question and its reminder, which fired after this device's history began, are \
         not shown: the reminder is dated by the question"
    );
    assert!(first_seen(&device(NOON + 20_000)).is_empty());
    assert!(
        first_seen(&device(u64::MAX)).is_empty(),
        "a grant whose history reaches back to no moment reaches no item"
    );

    // The first question is not one this device is shown, so naming it tells the device nothing.
    let hidden = owner_inbox(&attention)
        .into_iter()
        .find(|item| item.first_seen_ms.get() == NOON)
        .expect("the first question");
    let named = vec![at_revision(&attention, &hidden.key)];
    let outcome = attention
        .acknowledge(
            &actor("device:phone"),
            &device(NOON + 5_000),
            &named,
            reading(due),
        )
        .expect("the batch is decided");
    assert!(outcome.acknowledged.is_empty(), "{outcome:?}");
    assert_eq!(outcome.stale, vec![hidden.key.clone()]);

    // Named at a revision it does not have yet, an item the device is not shown is stale too: a
    // device is told no revision of an item it does not see, which would tell it the item exists.
    let ahead = vec![AttentionItemRevision {
        key: hidden.key.clone(),
        revision: U64::new(hidden.revision.get() + 1),
    }];
    attention
        .check_revisions(&device(NOON + 5_000), &ahead)
        .expect("an item the device is not shown has no revision to be ahead of");
    let outcome = attention
        .acknowledge(
            &actor("device:phone"),
            &device(NOON + 5_000),
            &ahead,
            reading(due),
        )
        .expect("the batch is decided");
    assert_eq!(outcome.stale, vec![hidden.key.clone()]);
    assert!(
        attention.check_revisions(&device(0), &ahead).is_err(),
        "the control: a device whose history reaches every moment, shown the item, is told it named \
         a revision ahead"
    );

    // The device shown the item names the number it was shown for it.
    let shown = attention
        .inbox(&actor("device:phone"), &device(NOON), true)
        .expect("the store is this owner's")
        .into_iter()
        .find(|item| item.key == hidden.key)
        .expect("the device is shown the first question")
        .revision;
    let outcome = attention
        .acknowledge(
            &actor("device:phone"),
            &device(NOON),
            &[AttentionItemRevision {
                key: hidden.key.clone(),
                revision: shown,
            }],
            reading(due),
        )
        .expect("the batch is decided");
    assert_eq!(outcome.acknowledged, vec![hidden.key]);
}

// ----- Sessions that end ---------------------------------------------------------------------

/// KR-REQ-24.11: a closing session decides no timer and hands off no announcement; its end takes
/// its live conditions out of the inbox as ended rather than answered, keeps its review work and
/// its gaps, takes nothing more from it, and changes nothing when repeated.
#[test]
fn a_session_that_ends_ends_its_live_conditions_and_keeps_its_review_work() {
    let mut attention = engine();
    feed(
        &mut attention,
        &[
            pending(session(1), 1, 0, question(1)),
            approval(session(1), 1, "req-1"),
            turn(session(1), 1, "turn-1"),
            // A gap in session one's ledger.
            pending(session(1), 4, 0, question(2)),
            pending(session(2), 1, 0, question(3)),
        ],
        0,
    );
    // While session one is closing, nothing of it is handed off and none of its timers decided.
    let closing = |origin: &Origin| (*origin != Origin::Session(session(1))).then_some(u64::MAX);
    let offered = attention
        .take_announcements(&|item| item.session_id != Some(session(1)))
        .expect("the store is this owner's");
    assert!(offered.iter().all(|one| one.session_id != Some(session(1))));
    attention
        .tick(reading(IDLE_REMINDER_MS + 1), &closing)
        .expect("the store records the decision");
    assert!(
        owner_inbox(&attention).iter().all(|item| {
            item.rule != AttentionRule::InputIdleReminder || item.session_id.0 != Some(session(1))
        }),
        "no reminder for the closing session"
    );

    let outcomes = attention
        .finalise(session(1), reading(IDLE_REMINDER_MS + 2))
        .expect("the store records the end");
    let ended = outcomes
        .iter()
        .filter(|outcome| matches!(outcome, Outcome::Ended { .. }))
        .count();
    assert_eq!(
        ended, 3,
        "two requests and the approval end with the session"
    );
    assert!(
        outcomes
            .iter()
            .all(|outcome| matches!(outcome, Outcome::Ended { .. })),
        "and none of them is answered or resolved"
    );
    let left = owner_inbox(&attention);
    assert!(
        left.iter()
            .any(|item| item.rule == AttentionRule::ReviewReady
                && item.session_id.0 == Some(session(1))),
        "completed work awaiting review outlives the session"
    );
    assert!(
        left.iter()
            .any(|item| item.session_id.0 == Some(session(2))),
        "another session is not touched"
    );
    assert!(
        attention
            .gaps()
            .expect("the store is this owner's")
            .iter()
            .any(|gap| gap.session_id.0 == Some(session(1))),
        "the gap stays"
    );

    // Nothing more is taken from a session that has ended, and ending it again changes nothing.
    let late = attention
        .apply(
            &pending(session(1), 5, 0, question(4)),
            reading(IDLE_REMINDER_MS + 3),
        )
        .expect("the store records the decision");
    assert!(late.is_empty());
    assert_eq!(
        attention
            .engine()
            .expect("the store is this owner's")
            .consumed(Origin::Session(session(1)), AttentionSource::Questions),
        Some(4)
    );
    let again = attention
        .finalise(session(1), reading(IDLE_REMINDER_MS + 4))
        .expect("the store records the end");
    assert!(again.is_empty());
}

/// A session that has ended is read to the end for good: what it left is decided without waiting.
#[test]
fn a_session_that_has_ended_is_read_to_the_end_for_good() {
    let mut attention = engine();
    attention
        .rebuild(&[turn(session(1), 1, "turn-1")], reading(0))
        .expect("the store records the page");
    attention
        .finalise(session(1), reading(0))
        .expect("the store records the end");
    let nothing_read = |_: &Origin| None;
    let outcomes = attention
        .tick(reading(1_000), &nothing_read)
        .expect("the store records the decision");
    assert!(
        outcomes
            .iter()
            .any(|outcome| matches!(outcome, Outcome::Notified { .. })),
        "the review work it left is announced"
    );
}

// ----- The workflow journal's alerts ---------------------------------------------------------

/// The attention item half of KR-REQ-25.16 and KR-REQ-17.57: a workflow or a chain paused by its
/// own limits raises one item, a resume ends it, and the journal's numbering, which holds other
/// events between the alerts, is not a gap.
#[test]
fn the_workflow_journal_s_numbering_has_holes_that_are_not_gaps() {
    let mut attention = engine();
    let chain = AttentionAutomationSubject::CausalChain {
        causal_root_id: kr_protocol::ids::CausalRootId::new(Uuid::from_bytes([6; 16])),
    };
    let outcomes = attention
        .apply(&paused(3, workflow(1, 2), Some(grant(1))), reading(0))
        .expect("the store records the decision");
    assert_eq!(raised(&outcomes), vec![AttentionRule::AutomationPaused]);
    let outcomes = attention
        .apply(&paused(9, chain.clone(), Some(grant(1))), reading(1_000))
        .expect("the store records the decision");
    assert_eq!(raised(&outcomes), vec![AttentionRule::AutomationPaused]);
    assert!(
        attention
            .gaps()
            .expect("the store is this owner's")
            .is_empty(),
        "six other events between two alerts are not a range retention took"
    );
    let items = owner_inbox(&attention);
    assert_eq!(items.len(), 2);
    for item in &items {
        assert!(item.trusted);
        assert!(item.session_id.0.is_none());
        assert!(
            item.summary.is_present(),
            "the journal's own words are kept"
        );
    }
    // A repeat of the same pause is the same item.
    attention
        .apply(&paused(11, workflow(1, 2), Some(grant(1))), reading(2_000))
        .expect("the store records the decision");
    assert_eq!(owner_inbox(&attention).len(), 2);
    // The revision enabled again ends its item; the chain's stays.
    let outcomes = attention
        .apply(&resumed(15, workflow(1, 2)), reading(3_000))
        .expect("the store records the decision");
    assert!(matches!(outcomes.as_slice(), [Outcome::Resolved { .. }]));
    let left = owner_inbox(&attention);
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].automation, Nullable::some(chain));
}

/// KR-REQ-25.20, the attention item of a workflow's notice node: one notice raises one notable,
/// trusted item under the grant the event names, holding the workflow author's words clipped to 512
/// bytes on a character boundary; one item belongs to one node of one run, whatever words a later
/// notice for it carries; and the same events replayed raise the same items and announce nothing.
#[test]
fn a_notice_event_raises_an_item_keyed_by_run_and_node() {
    let run = |byte: u8| WorkflowRunId::new(Uuid::from_bytes([byte; 16]));

    let mut attention = engine();
    let outcomes = attention
        .apply(
            &automation_notice(1, run(1), "build", "the build is done", Some(grant(1))),
            reading(0),
        )
        .expect("the store records the decision");
    assert_eq!(raised(&outcomes), vec![AttentionRule::AutomationNotice]);
    let items = owner_inbox(&attention);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].level, AttentionLevel::Notable);
    assert!(items[0].trusted);
    assert_eq!(items[0].routing, AttentionRouting::OwnerPolicy);
    assert!(items[0].session_id.0.is_none());
    let item = only_item(&attention);
    assert_eq!(item.grant, Some(grant(1)));
    assert_eq!(item.automation, Some(workflow(1, 2)));
    assert_eq!(item.text, Text::Host("the build is done".to_owned()));

    // Bytes 0 to 509 are one-byte characters and the euro sign takes bytes 510 to 512, so the 512th
    // byte lies inside it: the longest prefix that ends on a character boundary is the 510 bytes
    // before it.
    let long = format!("{}\u{20ac}{}", "a".repeat(510), "b".repeat(100));
    assert_eq!(long.len(), 613);
    let mut clipped = engine();
    clipped
        .apply(
            &automation_notice(1, run(1), "build", &long, None),
            reading(0),
        )
        .expect("the store records the decision");
    let Text::Host(kept) = only_item(&clipped).text else {
        panic!("the workflow author's words are kept as the host's text");
    };
    assert_eq!(kept.len(), 510);
    assert_eq!(kept, "a".repeat(510));

    // Two nodes of one run, and the same two nodes of a second run, are four items.
    let events = [
        automation_notice(1, run(1), "build", "the build is done", None),
        automation_notice(2, run(1), "deploy", "the deploy is done", None),
        automation_notice(3, run(2), "build", "the build is done", None),
        automation_notice(4, run(2), "deploy", "the deploy is done", None),
    ];
    let mut live = engine();
    let mut announced = false;
    for (sequence, event) in (0_u64..).zip(&events) {
        let outcomes = live
            .apply(event, reading(1_000 * sequence))
            .expect("the store records the decision");
        announced |= outcomes
            .iter()
            .any(|outcome| matches!(outcome, Outcome::Notified { .. }));
    }
    let items = owner_inbox(&live);
    assert_eq!(items.len(), 4);
    let keys: std::collections::HashSet<_> = items.iter().map(|item| item.key.clone()).collect();
    assert_eq!(keys.len(), 4);
    assert!(announced, "the notices are announced as they happen");

    // Another notice for a node that already has an item, in other words, is that item again.
    live.apply(
        &automation_notice(5, run(1), "build", "the build is done again", None),
        reading(4_000),
    )
    .expect("the store records the decision");
    assert_eq!(owner_inbox(&live).len(), 4);

    // The same events read back raise the same four items and announce nothing.
    let mut replayed = engine();
    let outcomes = replayed
        .rebuild(&events, reading(10_000))
        .expect("the store records the decision");
    assert_eq!(raised(&outcomes), vec![AttentionRule::AutomationNotice; 4]);
    assert!(
        !outcomes
            .iter()
            .any(|outcome| matches!(outcome, Outcome::Notified { .. })),
        "a replay announces nothing"
    );
    assert_eq!(owner_inbox(&replayed).len(), 4);
}

/// A host whose authority feed removed it raises one urgent item of the environment's own, which
/// the owner and a device that manages the host see and a device that only views a session does
/// not; the same answer repeated is the same item; and the host reading another feed ends it. The
/// source numbers a notice by the moment it was recorded, so the distance between two is not a gap.
#[test]
fn a_removed_authority_feed_raises_one_item_until_the_host_reads_another() {
    let mut attention = engine();
    let removed = |at: u64| {
        SourceEvent::new(
            EventCursor::new(AttentionSource::Authority, at),
            TimestampMs::new(NOON + at),
            EventKind::AuthorityFeedRemoved,
        )
    };
    let outcomes = attention
        .apply(&removed(1_700_000_000_000), reading(0))
        .expect("the store records the decision");
    assert_eq!(raised(&outcomes), vec![AttentionRule::AuthorityFeedRemoved]);
    attention
        .apply(&removed(1_700_000_000_000), reading(1_000))
        .expect("the same answer again");
    assert!(
        attention
            .gaps()
            .expect("the store is this owner's")
            .is_empty(),
        "a notice numbered by its moment leaves no range retention took"
    );

    let items = owner_inbox(&attention);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].rule, AttentionRule::AuthorityFeedRemoved);
    assert_eq!(items[0].level, AttentionLevel::Urgent);
    assert!(items[0].trusted);
    assert!(items[0].session_id.0.is_none());
    assert!(items[0].summary.is_present());

    let scope = |host_manage: bool| DeviceScope {
        grant_id: GrantId::new(Uuid::from_bytes([1; 16])),
        session_view: true,
        automation_manage: false,
        host_manage,
        items_readable: false,
        admits_session: &|_| true,
        history_from_ms: 0,
        change_set_floor: &|_| None,
        change_set_holds: &|_, _| false,
    };
    let managing = attention
        .inbox(&actor("device:phone"), &Viewer::Device(scope(true)), true)
        .expect("a device's view");
    assert_eq!(managing.len(), 1, "a device that manages the host is told");
    let viewing = attention
        .inbox(&actor("device:phone"), &Viewer::Device(scope(false)), true)
        .expect("a device's view");
    assert!(viewing.is_empty(), "a device that only views is not");

    let outcomes = attention
        .apply(
            &SourceEvent::new(
                EventCursor::new(AttentionSource::Authority, 1_700_000_005_000),
                TimestampMs::new(NOON + 5_000),
                EventKind::AuthorityFeedLeft,
            ),
            reading(2_000),
        )
        .expect("the store records the decision");
    assert!(matches!(outcomes.as_slice(), [Outcome::Resolved { .. }]));
}

/// KR-REQ-24.11: a source whose record of this store's position ran ahead of the store is recovered
/// in one write: what it still holds is replayed, the rest is a gap, and a failed write is repeated
/// rather than half done.
#[test]
fn a_recovery_replays_what_is_left_and_marks_the_rest_as_a_gap_in_one_write() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    let mut attention =
        Attention::open(&path, reading(0), &opener()).expect("the feature store opens");
    attention
        .apply(&paused(3, workflow(1, 1), Some(grant(1))), reading(0))
        .expect("the store records the decision");

    // Another holder keeps the file's write lock, so the recovery's write is refused.
    let blocker = rusqlite::Connection::open(&path).expect("a second connection");
    blocker
        .execute_batch("BEGIN IMMEDIATE;")
        .expect("the write lock");
    let refused = attention.recover_source(
        Origin::Environment,
        AttentionSource::Automation,
        &[paused(9, workflow(2, 1), Some(grant(1)))],
        12,
        reading(1_000),
    );
    assert!(refused.is_err(), "the write is refused");
    assert!(
        attention
            .gaps()
            .expect("the store is this owner's")
            .is_empty(),
        "and nothing of the recovery is kept"
    );
    assert_eq!(
        attention
            .engine()
            .expect("the store is this owner's")
            .consumed(Origin::Environment, AttentionSource::Automation),
        Some(3)
    );
    blocker.execute_batch("ROLLBACK;").expect("the lock goes");
    drop(blocker);

    // The host stops before it tries again, and the store it opens is where it was.
    drop(attention);
    let mut attention =
        Attention::open(&path, reading(1_500), &opener()).expect("the feature store opens");
    assert!(
        attention
            .gaps()
            .expect("the store is this owner's")
            .is_empty()
    );
    assert_eq!(
        attention
            .engine()
            .expect("the store is this owner's")
            .consumed(Origin::Environment, AttentionSource::Automation),
        Some(3)
    );

    let outcomes = attention
        .recover_source(
            Origin::Environment,
            AttentionSource::Automation,
            &[paused(9, workflow(2, 1), Some(grant(1)))],
            12,
            reading(2_000),
        )
        .expect("the recovery is written");
    assert!(raised(&outcomes).contains(&AttentionRule::AutomationPaused));
    let gaps = attention.gaps().expect("the store is this owner's");
    assert_eq!(gaps.len(), 1);
    assert_eq!(gaps[0].from_sequence, U64::new(4));
    assert_eq!(gaps[0].to_sequence, Nullable::some(U64::new(13)));
    assert!(gaps[0].session_id.0.is_none());
    assert!(
        owner_inbox(&attention).iter().all(|item| item.uncertain),
        "every unresolved automation item is uncertain, the replayed one included"
    );
    assert_eq!(
        attention
            .engine()
            .expect("the store is this owner's")
            .consumed(Origin::Environment, AttentionSource::Automation),
        Some(12)
    );
}

// ----- Content fingerprints ------------------------------------------------------------------

/// KR-REQ-25.03: a notice is one condition whether or not its text came with it, so identical
/// notices fold inside the window under privacy mode too; a notice with neither an identifier nor a
/// fingerprint is its own record.
#[test]
fn a_notice_is_one_condition_whether_or_not_its_text_came_with_it() {
    let mut attention = engine();
    let print = fingerprint("deployment finished");
    feed(
        &mut attention,
        &[
            notice(session(1), 1, 0, "deployment finished", Some(print)),
            // The same notice with its text withheld.
            notice(session(1), 2, 1_000, "", Some(print)),
        ],
        0,
    );
    let items = owner_inbox(&attention);
    assert_eq!(items.len(), 1, "one condition");
    assert_eq!(items[0].occurrences, U64::new(2));

    feed(
        &mut attention,
        &[
            notice(session(1), 3, 2_000, "", None),
            notice(session(1), 4, 3_000, "", None),
        ],
        2_000,
    );
    assert_eq!(
        owner_inbox(&attention).len(),
        3,
        "two notices with nothing to know them by are two records"
    );
}

/// An adapter that fails for two sessions is a failure in each: each is shown to whoever sees its
/// session, and each ends with its own session's recovery.
#[test]
fn an_adapter_failing_for_two_sessions_is_two_failures() {
    let mut attention = engine();
    let git = || PluginId::new("git").expect("an identifier");
    let failed = |session_id: SessionId| {
        in_session(
            session_id,
            AttentionSource::HostEvents,
            1,
            0,
            EventKind::AdapterFailed {
                plugin_id: git(),
                session_id: Some(session_id),
                detail: "the index is locked".to_owned(),
            },
        )
    };
    feed(&mut attention, &[failed(session(1)), failed(session(2))], 0);
    let failures = |attention: &Attention| -> Vec<AttentionItem> {
        owner_inbox(attention)
            .into_iter()
            .filter(|item| item.rule == AttentionRule::AdapterFailed)
            .collect()
    };
    assert_eq!(failures(&attention).len(), 2);

    let admits_one = |candidate: SessionId| candidate == session(1);
    let device = Viewer::Device(DeviceScope {
        grant_id: grant(1),
        session_view: true,
        automation_manage: false,
        host_manage: false,
        items_readable: false,
        admits_session: &admits_one,
        history_from_ms: 0,
        change_set_floor: &|_| None,
        change_set_holds: &|_, _| false,
    });
    let seen = attention
        .inbox(&actor("device:phone"), &device, true)
        .expect("the store is this owner's");
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].session_id.0, Some(session(1)));

    feed(
        &mut attention,
        &[in_session(
            session(2),
            AttentionSource::HostEvents,
            2,
            1_000,
            EventKind::AdapterRecovered { plugin_id: git() },
        )],
        1_000,
    );
    let left = failures(&attention);
    assert_eq!(
        left.len(),
        1,
        "session two's recovery ends session two's failure"
    );
    assert_eq!(left[0].session_id.0, Some(session(1)));
}

/// The environment's own report about an adapter and a session's report about another never share
/// an item, even when the environment's adapter identifier starts with that session's identifier
/// and the separator, which an identifier may hold.
#[test]
fn an_environment_report_and_a_session_report_about_adapters_stay_apart() {
    let mut attention = engine();
    let lookalike = PluginId::new(format!("{}|git", session(1))).expect("an identifier");
    let git = PluginId::new("git").expect("an identifier");
    feed(
        &mut attention,
        &[
            SourceEvent::new(
                EventCursor::new(AttentionSource::Receipts, 1),
                TimestampMs::new(NOON),
                EventKind::AdapterFailed {
                    plugin_id: lookalike.clone(),
                    session_id: None,
                    detail: "the helper exited".to_owned(),
                },
            ),
            in_session(
                session(1),
                AttentionSource::HostEvents,
                1,
                0,
                EventKind::AdapterFailed {
                    plugin_id: git,
                    session_id: Some(session(1)),
                    detail: "the index is locked".to_owned(),
                },
            ),
        ],
        0,
    );
    let failures = |attention: &Attention| -> Vec<AttentionItem> {
        owner_inbox(attention)
            .into_iter()
            .filter(|item| item.rule == AttentionRule::AdapterFailed)
            .collect()
    };
    assert_eq!(failures(&attention).len(), 2);

    feed(
        &mut attention,
        &[SourceEvent::new(
            EventCursor::new(AttentionSource::Receipts, 2),
            TimestampMs::new(NOON + 1_000),
            EventKind::AdapterRecovered {
                plugin_id: lookalike,
            },
        )],
        1_000,
    );
    let left = failures(&attention);
    assert_eq!(
        left.len(),
        1,
        "the environment's recovery ends its own report only"
    );
    assert_eq!(left[0].session_id.0, Some(session(1)));
}

/// A notice with neither an identifier nor a fingerprint is its own record, and a record is named
/// by its origin as well as its place: two sessions' records about one session never fold.
#[test]
fn notices_without_an_identity_from_two_origins_stay_apart() {
    let mut attention = engine();
    let notice_from = |origin: SessionId| {
        in_session(
            origin,
            AttentionSource::HostEvents,
            1,
            0,
            EventKind::ApplicationNotice {
                session_id: session(3),
                notice: ApplicationNotice {
                    id: None,
                    title: None,
                    body: "build finished".to_owned(),
                    lease_held: false,
                    fingerprint: None,
                },
            },
        )
    };
    feed(
        &mut attention,
        &[notice_from(session(1)), notice_from(session(2))],
        0,
    );
    assert_eq!(
        owner_inbox(&attention)
            .iter()
            .filter(|item| item.rule == AttentionRule::ApplicationNotice)
            .count(),
        2
    );
}

/// KR-REQ-24.11: the store holds none of a session's text, so privacy mode has nothing to remove
/// from it and nothing a later read could restore.
#[test]
fn the_store_keeps_none_of_a_session_s_text() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    {
        let mut attention =
            Attention::open(&path, reading(0), &opener()).expect("the feature store opens");
        let secret_question = SourceEvent::new(
            EventCursor::in_session(session(1), AttentionSource::Questions, 1),
            TimestampMs::new(NOON),
            EventKind::QuestionPending {
                question_id: question(1),
                session_id: session(1),
                verified: true,
                pending_since_ms: TimestampMs::new(NOON),
                pending_since_anchor: None,
                summary: "ZEPHYRQUESTION".to_owned(),
            },
        );
        let secret_notice = notice(
            session(1),
            1,
            0,
            "ZEPHYRNOTICE",
            Some(fingerprint("ZEPHYRNOTICE")),
        );
        let secret_command = in_session(
            session(1),
            AttentionSource::Receipts,
            1,
            0,
            EventKind::CommandCompleted {
                session_id: session(1),
                command: "ZEPHYRCOMMAND".to_owned(),
                exit_code: 1,
            },
        );
        feed(
            &mut attention,
            &[secret_question, secret_notice, secret_command],
            0,
        );
        attention
            .tick(reading(IDLE_REMINDER_MS + 1), &all_read)
            .expect("the store records the decision");
        assert_eq!(owner_inbox(&attention).len(), 4);
    }
    let mut stored = Vec::new();
    for name in ["attention.db", "attention.db-wal"] {
        if let Ok(bytes) = std::fs::read(directory.path().join(name)) {
            stored.extend(bytes);
        }
    }
    assert!(!stored.is_empty());
    for secret in ["ZEPHYRQUESTION", "ZEPHYRNOTICE", "ZEPHYRCOMMAND"] {
        assert!(
            !stored
                .windows(secret.len())
                .any(|window| window == secret.as_bytes()),
            "{secret} is not in the store"
        );
    }
}

// ----- Actions ---------------------------------------------------------------------------------

fn action(id: &str, digest: u8) -> ActionKey {
    ActionKey {
        actor: actor("device:phone"),
        action_id: id.to_owned(),
        method: "attention.acknowledge".to_owned(),
        digest: vec![digest; 32],
    }
}

/// An action is performed once, in the write that records it: a repeat is answered from the
/// record, a different request under the same identity is refused, and an action whose admission
/// lapsed is not performed and leaves no record.
#[test]
fn an_action_is_performed_once_and_answered_from_its_record() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    let mut attention =
        Attention::open(&path, reading(0), &opener()).expect("the feature store opens");
    feed(&mut attention, &[approval(session(1), 1, "req-1")], 0);
    let key = owner_inbox(&attention)[0].key.clone();
    let items = [at_revision(&attention, &key)];

    let encode = |answer: &Answer| format!("{answer:?}").into_bytes();
    let first = attention
        .perform(
            &action("a-1", 1),
            Mutation::Acknowledge {
                viewer: &Viewer::Owner,
                items: &items,
            },
            reading(1_000),
            || Ok(()),
            encode,
        )
        .expect("the action is performed");
    let Performed::Done(Answer::Acknowledged(result)) = first else {
        panic!("a first performance answers with the effect");
    };
    assert_eq!(result.acknowledged, vec![key.clone()]);

    let repeat = attention
        .perform(
            &action("a-1", 1),
            Mutation::Acknowledge {
                viewer: &Viewer::Owner,
                items: &items,
            },
            reading(2_000),
            || panic!("a repeat is not admitted again"),
            encode,
        )
        .expect("a repeat is answered");
    let Performed::Retained(record) = repeat else {
        panic!("a repeat is answered from the record");
    };
    assert_eq!(record.answer, encode(&Answer::Acknowledged(result)));

    assert!(matches!(
        attention.perform(
            &action("a-1", 2),
            Mutation::QuietHours(None),
            reading(3_000),
            || Ok(()),
            encode,
        ),
        Err(kr_attention::Error::ActionConflict { .. })
    ));

    let lapsed = attention.perform(
        &action("a-2", 3),
        Mutation::QuietHours(Some(QuietHours {
            start_minute: U64::new(0),
            end_minute: U64::new(60),
            zone: Nullable::null(),
        })),
        reading(4_000),
        || {
            Err(kr_attention::Error::StoreUnreadable {
                field: "the admission lapsed",
            })
        },
        encode,
    );
    assert!(lapsed.is_err());
    assert!(
        attention
            .answered(&actor("device:phone"), "a-2")
            .expect("the records are readable")
            .is_none(),
        "a refused action leaves no record"
    );
    assert!(
        attention
            .engine()
            .expect("the store is this owner's")
            .quiet_hours()
            .is_none(),
        "and no effect"
    );

    // A lapsed admission is the answer whatever else is wrong with the request: a revision the host
    // never handed out and a version it never held are not weighed under authority that has gone.
    let lapse = || -> kr_attention::Result<()> {
        Err(kr_attention::Error::StoreUnreadable {
            field: "the admission lapsed",
        })
    };
    let ahead = [AttentionItemRevision {
        key: key.clone(),
        revision: U64::new(items[0].revision.get() + 5),
    }];
    assert!(matches!(
        attention.perform(
            &action("a-3", 4),
            Mutation::Acknowledge {
                viewer: &Viewer::Owner,
                items: &ahead,
            },
            reading(4_000),
            lapse,
            encode,
        ),
        Err(kr_attention::Error::StoreUnreadable { .. })
    ));
    let never = ReviewSubject::CompletedTurn {
        session_id: session(1),
        turn_id: AgentTurnId::new("turn-9").expect("an identifier"),
    };
    assert!(matches!(
        attention.perform(
            &action("a-4", 5),
            Mutation::Review {
                viewer: &Viewer::Owner,
                subject: &never,
                version: 7,
            },
            reading(4_000),
            lapse,
            encode,
        ),
        Err(kr_attention::Error::StoreUnreadable { .. })
    ));
    for id in ["a-3", "a-4"] {
        assert!(
            attention
                .answered(&actor("device:phone"), id)
                .expect("the records are readable")
                .is_none()
        );
    }

    // The record outlives the value that wrote it, and goes when its time is up.
    drop(attention);
    let mut reopened =
        Attention::open(&path, reading(5_000), &opener()).expect("the feature store opens");
    assert!(
        reopened
            .answered(&actor("device:phone"), "a-1")
            .expect("the records are readable")
            .is_some()
    );
    assert_eq!(
        reopened
            .forget_actions_before(NOON + 1_001)
            .expect("the records go"),
        1
    );
    assert!(
        reopened
            .answered(&actor("device:phone"), "a-1")
            .expect("the records are readable")
            .is_none()
    );
}

// ----- A store that reopens as it was written ------------------------------------------------

/// KR-REQ-24.11: a write changes the rows that changed and no others: one actor's acknowledgement
/// of one item writes that acknowledgement, that actor's revision and the owner's claim.
#[test]
fn a_write_changes_only_the_rows_that_changed() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    let mut attention =
        Attention::open(&path, reading(0), &opener()).expect("the feature store opens");
    feed(
        &mut attention,
        &[
            pending(session(1), 1, 0, question(1)),
            approval(session(2), 1, "req-1"),
            turn(session(3), 1, "turn-1"),
        ],
        0,
    );
    attention
        .acknowledge_visit(
            &actor("local:501"),
            &Viewer::Owner,
            session(3),
            1,
            Vec::new(),
        )
        .expect("the store records the visit");

    // Every row written from here on is counted, table by table.
    let watcher = rusqlite::Connection::open(&path).expect("a second connection");
    let tables: Vec<String> = {
        let mut statement = watcher
            .prepare(
                "SELECT name FROM sqlite_master WHERE type = 'table' AND name LIKE 'attention_%'",
            )
            .expect("the tables are listed");
        statement
            .query_map([], |row| row.get(0))
            .expect("the tables are listed")
            .collect::<Result<_, _>>()
            .expect("the tables are listed")
    };
    assert!(tables.len() > 15, "every table the store keeps");
    watcher
        .execute_batch("CREATE TABLE written (name TEXT NOT NULL);")
        .expect("the count is kept");
    for table in &tables {
        for change in ["INSERT", "UPDATE", "DELETE"] {
            watcher
                .execute_batch(&format!(
                    "CREATE TRIGGER written_{table}_{change} AFTER {change} ON {table}
                     BEGIN INSERT INTO written VALUES ('{table}'); END;"
                ))
                .expect("the count is kept");
        }
    }

    let key = owner_inbox(&attention)
        .into_iter()
        .find(|item| item.session_id.0 == Some(session(2)))
        .expect("session two's approval")
        .key;
    let items = [at_revision(&attention, &key)];
    attention
        .acknowledge(
            &actor("device:phone"),
            &Viewer::Owner,
            &items,
            reading(1_000),
        )
        .expect("the store records the acknowledgement");

    let written: Vec<(String, i64)> = {
        let mut statement = watcher
            .prepare("SELECT name, COUNT(*) FROM written GROUP BY name ORDER BY name")
            .expect("the count is read");
        statement
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .expect("the count is read")
            .collect::<Result<_, _>>()
            .expect("the count is read")
    };
    assert_eq!(
        written,
        vec![
            ("attention_actors".to_owned(), 1),
            ("attention_item_acks".to_owned(), 1),
            ("attention_owner".to_owned(), 1),
        ]
    );
}

/// What a store keeps of its state, in a form two stores can be compared by.
fn kept(attention: &Attention) -> String {
    let engine = attention.engine().expect("the store is this owner's");
    let items: Vec<_> = engine
        .items()
        .map(|item| {
            format!(
                "{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{}|{:?}|{:?}|{}|{}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{}|{:?}|{}|{}",
                item.key,
                item.rule,
                item.source,
                item.origin,
                item.session_id,
                item.text,
                item.grant,
                item.automation,
                item.revision,
                item.routing,
                item.level,
                item.steps_taken,
                item.occurrences,
                item.first_seen_ms,
                item.last_seen_ms,
                item.notification,
                item.anchor,
                item.last_notified_ms,
                item.announced_anchor,
                item.announced_level,
                item.announcements,
                item.pending_handoff,
                item.uncertain,
                item.deferred,
            )
        })
        .collect();
    let pending: Vec<_> = engine
        .pending_inputs()
        .iter()
        .map(|(question_id, input)| {
            format!(
                "{question_id}|{}|{:?}|{:?}|{}",
                input.session_id, input.record, input.pending_since_ms, input.reminded
            )
        })
        .collect();
    let actors: Vec<_> = ["device:phone", "local:501"]
        .into_iter()
        .map(|name| {
            attention
                .revision(&actor(name))
                .expect("the store is this owner's")
        })
        .collect();
    format!(
        "items {items:?}\nacks {:?}\nactors {actors:?}\nconsumed {:?}\ngaps {:?}\npending {pending:?}\nquiet {:?}\nfinalised {:?}\nrevision {}\nannouncement {}\ndropped {}\nsessions {:?}\nsubjects {:?}\nreviews {:?}",
        engine.all_acknowledgements(),
        engine.all_consumed(),
        engine.gaps(),
        engine.quiet_hours(),
        engine.finalised(),
        engine.next_revision(),
        engine.next_announcement(),
        engine.dropped(),
        attention
            .visits()
            .expect("the store is this owner's")
            .sessions(),
        attention
            .reviews()
            .expect("the store is this owner's")
            .subjects()
            .collect::<Vec<_>>(),
        attention
            .reviews()
            .expect("the store is this owner's")
            .all_acknowledgements(),
    )
}

/// A small deterministic stream of choices.
struct Choices(u64);

impl Choices {
    fn next(&mut self, bound: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % bound
    }
}

/// KR-REQ-24.11: whatever sequence of events, timers, acknowledgements, visits, reviews and endings
/// a store is given, each write changes only the rows that changed, and a store reopened from the
/// file holds exactly what the value that wrote it held.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one arm per kind of change the stream can make"
)]
fn a_store_reopens_exactly_as_it_was_written() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    let mut attention =
        Attention::open(&path, reading(0), &opener()).expect("the feature store opens");
    let mut choices = Choices(0x5eed);
    let mut sequences = [[0u64; 4]; 4];
    let mut outbox = 0u64;
    let sessions = [session(1), session(2), session(3)];
    let mut at = 0;
    for step in 0..600u64 {
        at += 7_000 + choices.next(20_000);
        let now = reading(at);
        let pick = usize::try_from(choices.next(3)).expect("a small index");
        let session_id = sessions[pick];
        let mut next = |source: usize, jump: u64| {
            sequences[pick][source] += 1 + jump;
            sequences[pick][source]
        };
        match choices.next(15) {
            0 => {
                let id = QuestionId::new(Uuid::from_bytes(
                    [u8::try_from(choices.next(8)).expect("small"); 16],
                ));
                let sequence = next(0, 0);
                attention
                    .apply(&pending(session_id, sequence, at, id), now)
                    .expect("recorded");
            }
            1 => {
                let id = QuestionId::new(Uuid::from_bytes(
                    [u8::try_from(choices.next(8)).expect("small"); 16],
                ));
                let sequence = next(0, 0);
                attention
                    .apply(&answered(session_id, sequence, at, id), now)
                    .expect("recorded");
            }
            2 => {
                let body = format!("notice {}", choices.next(4));
                let sequence = next(1, choices.next(3) / 2);
                attention
                    .apply(
                        &notice(session_id, sequence, at, &body, Some(fingerprint(&body))),
                        now,
                    )
                    .expect("recorded");
            }
            3 => {
                let request = format!("req-{}", choices.next(3));
                let sequence = next(2, 0);
                attention
                    .apply(&approval(session_id, sequence, &request), now)
                    .expect("recorded");
            }
            4 => {
                let request = format!("req-{}", choices.next(3));
                let sequence = next(2, 0);
                attention
                    .apply(&approval_resolved(session_id, sequence, &request), now)
                    .expect("recorded");
            }
            5 => {
                let name = format!("turn-{}", choices.next(5));
                let sequence = next(3, 0);
                attention
                    .apply(&turn(session_id, sequence, &name), now)
                    .expect("recorded");
            }
            6 => {
                attention.tick(now, &all_read).expect("recorded");
            }
            7 => {
                let items = owner_inbox(&attention);
                if let Some(item) = items.get(usize::try_from(choices.next(4)).expect("small")) {
                    let revision = at_revision(&attention, &item.key);
                    attention
                        .acknowledge(&actor("device:phone"), &Viewer::Owner, &[revision], now)
                        .expect("recorded");
                }
            }
            8 => {
                attention
                    .acknowledge_visit(
                        &actor("local:501"),
                        &Viewer::Owner,
                        session_id,
                        choices.next(6),
                        Vec::new(),
                    )
                    .expect("recorded");
            }
            9 => {
                let subject = ReviewSubject::CompletedTurn {
                    session_id,
                    turn_id: AgentTurnId::new(format!("turn-{}", choices.next(5)))
                        .expect("an identifier"),
                };
                // A subject the host does not hold is refused; either answer is fine here.
                let _ = attention.acknowledge_review(
                    &actor("local:501"),
                    &Viewer::Owner,
                    &subject,
                    1,
                    now,
                );
            }
            10 => {
                let taken = attention
                    .take_announcements(&|_| true)
                    .expect("the store is this owner's");
                let settled: Vec<_> = taken.into_iter().map(|one| (one.key, one.number)).collect();
                attention.settle_announcements(&settled).expect("recorded");
            }
            11 => {
                if choices.next(10) == 0 {
                    attention.finalise(session_id, now).expect("recorded");
                }
            }
            12 => {
                // The workflow journal's numbering has holes that are not gaps.
                outbox += 1 + choices.next(4);
                let subject = workflow(u8::try_from(choices.next(3)).expect("small"), 1);
                let event = if choices.next(3) == 0 {
                    resumed(outbox, subject)
                } else {
                    let under = (choices.next(2) == 0).then(|| grant(1));
                    paused(outbox, subject, under)
                };
                attention.apply(&event, now).expect("recorded");
            }
            13 => {
                // A range of one session's notices that can never be read.
                let from = sequences[pick][1] + 1;
                attention
                    .note_gap(
                        Origin::Session(session_id),
                        AttentionSource::HostEvents,
                        from,
                        None,
                    )
                    .expect("recorded");
            }
            _ => {
                let window = (choices.next(2) == 0).then(|| QuietHours {
                    start_minute: U64::new(choices.next(1_440)),
                    end_minute: U64::new(choices.next(1_440)),
                    zone: Nullable::null(),
                });
                attention.set_quiet_hours(window).expect("recorded");
            }
        }
        if step % 50 == 49 {
            let before = kept(&attention);
            drop(attention);
            attention =
                Attention::open(&path, reading(at), &opener()).expect("the feature store opens");
            assert_eq!(
                kept(&attention),
                before,
                "the store reopened as it was written after step {step}"
            );
        }
    }
    assert!(
        !owner_inbox(&attention).is_empty(),
        "the stream left work in the inbox"
    );
}

/// The one item an engine holds.
fn only_item(attention: &Attention) -> Item {
    let engine = attention.engine().expect("the store is this owner's");
    let mut items = engine.items();
    let item = items.next().expect("one item").clone();
    assert!(items.next().is_none(), "no other item");
    item
}

/// A quiet-hours window that covers noon, which every reading in these tests falls inside until
/// the clock moves two hours on.
fn quiet_over_noon() -> QuietHours {
    QuietHours {
        start_minute: U64::new(11 * 60),
        end_minute: U64::new(13 * 60),
        zone: Nullable::null(),
    }
}

/// The time an announcement was decided is kept through the release quiet hours give it, and
/// through a restart, while the time of the last announcement moves to the release. The control:
/// an announcement nothing holds back has the one time for both.
#[test]
fn a_released_announcement_keeps_the_time_it_was_decided() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    let mut attention =
        Attention::open(&path, reading(0), &opener()).expect("the feature store opens");
    attention
        .set_quiet_hours(Some(quiet_over_noon()))
        .expect("the store records the window");
    attention
        .apply(&approval(session(1), 1, "req-1"), reading(1_000))
        .expect("the store records the decision");
    let decided = TimestampMs::new(NOON + 1_000);
    let held = only_item(&attention);
    assert!(held.deferred, "quiet hours hold it back");
    assert_eq!(held.decided_at_ms, Some(decided));
    assert_eq!(held.last_notified_ms, Some(decided));

    drop(attention);
    let mut attention =
        Attention::open(&path, reading(2_000), &opener()).expect("the feature store opens");
    assert_eq!(
        only_item(&attention).decided_at_ms,
        Some(decided),
        "a restart keeps it"
    );

    // Two hours on the window has ended and the held announcement is released.
    let after = HostReading::new(boot(), 7_200_000, NOON + 7_200_000, true);
    let outcomes = attention
        .tick(after, &all_read)
        .expect("the store records the release");
    assert!(
        outcomes
            .iter()
            .any(|outcome| matches!(outcome, Outcome::Released { .. })),
        "released: {outcomes:?}"
    );
    let released = only_item(&attention);
    assert!(!released.deferred);
    assert_eq!(
        released.last_notified_ms,
        Some(TimestampMs::new(NOON + 7_200_000)),
        "the last announcement is the release"
    );
    assert_eq!(
        released.decided_at_ms,
        Some(decided),
        "and the decision keeps the time it was made"
    );

    // The control: nothing held back, one time for both.
    let mut attention = engine();
    attention
        .apply(&approval(session(1), 1, "req-1"), reading(1_000))
        .expect("the store records the decision");
    let sent = only_item(&attention);
    assert!(!sent.deferred);
    assert_eq!(sent.decided_at_ms, Some(decided));
    assert_eq!(sent.last_notified_ms, sent.decided_at_ms);
}

/// A store written under the schema before the time of decision was kept is brought forward once,
/// as it opens: every item it holds is given the time of its last announcement, and the store
/// records the schema it now is. So is one written under the schema after that, which differs in no
/// table. One older than that is refused, as any store of another schema is.
#[test]
fn a_store_from_before_the_time_of_decision_was_kept_is_brought_forward_once() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    let mut attention =
        Attention::open(&path, reading(0), &opener()).expect("the feature store opens");
    attention
        .apply(&approval(session(1), 1, "req-1"), reading(1_000))
        .expect("the store records the decision");
    let announced = only_item(&attention).last_notified_ms;
    assert!(announced.is_some());
    drop(attention);

    // The store as the previous build wrote it: no such column, and its schema's number.
    let raw = rusqlite::Connection::open(&path).expect("the file opens");
    raw.execute_batch(
        "ALTER TABLE attention_items DROP COLUMN decided_at_ms;
         ALTER TABLE attention_items DROP COLUMN decided_generation;
         ALTER TABLE attention_items DROP COLUMN decided_private;
         UPDATE attention_schema SET version = 9;",
    )
    .expect("the previous shape");
    drop(raw);

    let attention =
        Attention::open(&path, reading(2_000), &opener()).expect("the previous schema opens");
    assert_eq!(
        only_item(&attention).decided_at_ms,
        announced,
        "the best time its store has for it"
    );
    assert_eq!(
        only_item(&attention).decided_privacy,
        None,
        "and no privacy state, which nothing recorded"
    );
    drop(attention);
    let raw = rusqlite::Connection::open(&path).expect("the file opens");
    let version: i64 = raw
        .query_row("SELECT version FROM attention_schema", [], |row| row.get(0))
        .expect("a version");
    assert_eq!(version, kr_attention::store::SCHEMA_VERSION);
    // A store from the build before the approvals source was read has the tables of this one and
    // is brought forward the same way, keeping what it holds.
    raw.execute("UPDATE attention_schema SET version = 10", [])
        .expect("the schema before the approvals source");
    drop(raw);
    let attention =
        Attention::open(&path, reading(2_500), &opener()).expect("the previous schema opens");
    assert_eq!(only_item(&attention).decided_at_ms, announced);
    drop(attention);
    let raw = rusqlite::Connection::open(&path).expect("the file opens");
    let version: i64 = raw
        .query_row("SELECT version FROM attention_schema", [], |row| row.get(0))
        .expect("a version");
    assert_eq!(version, kr_attention::store::SCHEMA_VERSION);
    // So does one from the build before the authority source and its rule were read.
    raw.execute("UPDATE attention_schema SET version = 11", [])
        .expect("the schema before the authority source");
    drop(raw);
    let attention =
        Attention::open(&path, reading(2_500), &opener()).expect("the previous schema opens");
    assert_eq!(only_item(&attention).decided_at_ms, announced);
    drop(attention);
    let raw = rusqlite::Connection::open(&path).expect("the file opens");
    let version: i64 = raw
        .query_row("SELECT version FROM attention_schema", [], |row| row.get(0))
        .expect("a version");
    assert_eq!(version, kr_attention::store::SCHEMA_VERSION);
    // One older than the oldest is refused.
    raw.execute("UPDATE attention_schema SET version = 8", [])
        .expect("an older schema");
    drop(raw);
    assert!(matches!(
        Attention::open(&path, reading(3_000), &opener()),
        Err(kr_attention::Error::StoreUnreadable {
            field: "schema version"
        })
    ));
}

/// A store written under schema 12 or 13, which does not read the rule for an agent that waits for
/// the person, differs from this build's schema in no table. It is brought forward once as it
/// opens, keeping what it holds, and a store of any schema after this build's is refused rather
/// than read.
#[test]
fn a_store_from_before_the_waiting_agent_rule_was_read_is_brought_forward_once() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    let mut attention =
        Attention::open(&path, reading(0), &opener()).expect("the feature store opens");
    attention
        .apply(&approval(session(1), 1, "req-1"), reading(1_000))
        .expect("the store records the decision");
    drop(attention);
    let stored_version = || -> i64 {
        rusqlite::Connection::open(&path)
            .expect("the file opens")
            .query_row("SELECT version FROM attention_schema", [], |row| row.get(0))
            .expect("a version")
    };
    let set_version = |version: i64| {
        rusqlite::Connection::open(&path)
            .expect("the file opens")
            .execute("UPDATE attention_schema SET version = ?1", [version])
            .expect("a schema");
    };

    set_version(12);
    let opened = Attention::open(&path, reading(2_000), &opener());
    assert!(
        opened.is_ok(),
        "a store of schema 12 opens: {:?}",
        opened.as_ref().err()
    );
    let attention = opened.expect("the previous schema opens");
    assert_eq!(
        only_item(&attention).rule,
        AttentionRule::PendingApproval,
        "the item it held is kept"
    );
    drop(attention);
    assert_eq!(
        stored_version(),
        kr_attention::store::SCHEMA_VERSION,
        "a store of schema 12 is brought forward to this build's schema as it opens"
    );

    set_version(13);
    drop(Attention::open(&path, reading(3_000), &opener()).expect("a store of schema 13 opens"));
    assert_eq!(
        stored_version(),
        kr_attention::store::SCHEMA_VERSION,
        "and so is one of schema 13"
    );
    drop(Attention::open(&path, reading(3_500), &opener()).expect("this build's schema opens"));
    assert_eq!(
        stored_version(),
        kr_attention::store::SCHEMA_VERSION,
        "and it stays there"
    );

    let after = kr_attention::store::SCHEMA_VERSION + 1;
    set_version(after);
    assert!(
        matches!(
            Attention::open(&path, reading(4_000), &opener()),
            Err(kr_attention::Error::StoreUnreadable {
                field: "schema version"
            })
        ),
        "a store of a schema after this build's is refused rather than read"
    );
    assert_eq!(stored_version(), after, "and is left as it was");
}

/// A store written under schema 15, which does not read the rule for a quiet link item, differs from
/// this build's schema in no table. It is brought forward once as it opens, every row it held is
/// read back as it was written, and a store of any schema after this build's is still refused.
#[test]
fn a_store_from_before_the_quiet_item_rule_was_read_is_brought_forward_with_every_row_equal() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    let mut attention =
        Attention::open(&path, reading(0), &opener()).expect("the feature store opens");
    attention
        .apply(&approval(session(1), 1, "req-1"), reading(1_000))
        .expect("the store records the approval");
    attention
        .apply(&failed(2, 2_000), reading(2_000))
        .expect("the store records the failed command");
    let written = owner_inbox(&attention);
    drop(attention);
    assert_eq!(written.len(), 2, "both rows were written");

    run_sql(&path, "UPDATE attention_schema SET version = 15;");
    let attention =
        Attention::open(&path, reading(3_000), &opener()).expect("a store of schema 15 opens");
    assert_eq!(
        owner_inbox(&attention),
        written,
        "every row is read back as it was written"
    );
    drop(attention);
    let recorded: i64 = rusqlite::Connection::open(&path)
        .expect("the file opens")
        .query_row("SELECT version FROM attention_schema", [], |row| row.get(0))
        .expect("a version");
    assert_eq!(
        recorded,
        kr_attention::store::SCHEMA_VERSION,
        "a store of schema 15 is brought forward to this build's schema as it opens"
    );

    run_sql(
        &path,
        &format!(
            "UPDATE attention_schema SET version = {};",
            kr_attention::store::SCHEMA_VERSION + 1
        ),
    );
    assert!(
        matches!(
            Attention::open(&path, reading(4_000), &opener()),
            Err(kr_attention::Error::StoreUnreadable {
                field: "schema version"
            })
        ),
        "a store of a schema after this build's is refused rather than read"
    );
}

/// A store that holds the entry of a quiet link item reads it back with the rule's word, as this
/// build wrote it and as a store of schema 15 brought forward, and every opening writes the whole
/// state again without losing it. The owner at this machine is shown none of it; a device that
/// selected the item capability is.
#[test]
fn a_store_that_holds_a_quiet_link_entry_reads_it_back_with_the_rules_word() {
    for found in [15, kr_attention::store::SCHEMA_VERSION] {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("attention.db");
        let mut attention =
            Attention::open(&path, reading(0), &opener()).expect("the feature store opens");
        attention
            .apply(
                &in_session(
                    session(1),
                    AttentionSource::Questions,
                    1,
                    1_000,
                    EventKind::ItemPending {
                        question_id: question(9),
                        session_id: session(1),
                    },
                ),
                reading(1_000),
            )
            .expect("the store records the item");
        drop(attention);
        run_sql(
            &path,
            &format!("UPDATE attention_schema SET version = {found};"),
        );

        for opening in 1..=2u64 {
            let attention = Attention::open(&path, reading(1_000 * (opening + 1)), &opener())
                .expect("the store opens");
            let admits_all = |_: SessionId| true;
            let device = Viewer::Device(DeviceScope {
                grant_id: grant(1),
                session_view: true,
                automation_manage: false,
                host_manage: true,
                items_readable: true,
                admits_session: &admits_all,
                history_from_ms: 0,
                change_set_floor: &|_| None,
                change_set_holds: &|_, _| false,
            });
            let listed: Vec<String> = attention
                .inbox(&actor("device:phone"), &device, true)
                .expect("the store is this owner's")
                .iter()
                .map(|item| item.rule.as_str().to_owned())
                .collect();
            assert_eq!(
                listed,
                ["attention.quiet_item"],
                "opening {opening} of a store found at {found} lists the entry with the rule's word"
            );
            assert!(
                owner_inbox(&attention).is_empty(),
                "the owner at this machine is shown no entry of a quiet item"
            );
            drop(attention);
            let stored: Vec<String> = {
                let raw = rusqlite::Connection::open(&path).expect("the file opens");
                let mut statement = raw
                    .prepare("SELECT rule FROM attention_items")
                    .expect("a statement");
                statement
                    .query_map([], |row| row.get(0))
                    .expect("the rows")
                    .collect::<Result<_, _>>()
                    .expect("the rules")
            };
            assert_eq!(
                stored,
                ["attention.quiet_item"],
                "the write of opening {opening} keeps the entry and its word"
            );
        }
    }
}

/// A bringing forward that cannot record the schema it reached is refused whole: what it made
/// before it failed goes with it, the store stays at the schema it was, and once nothing refuses
/// the write the same store is brought forward.
#[test]
fn a_bringing_forward_that_cannot_record_its_schema_is_rolled_back_whole() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    drop(Attention::open(&path, reading(0), &opener()).expect("the feature store opens"));
    // The store as schema 12 wrote it, with a table the bringing forward makes again, and a
    // trigger that refuses the write of the schema it reaches.
    let raw = rusqlite::Connection::open(&path).expect("the file opens");
    raw.execute_batch(
        "DROP TABLE attention_actions;
         UPDATE attention_schema SET version = 12;
         CREATE TRIGGER refuse_the_schema BEFORE UPDATE ON attention_schema
         BEGIN SELECT RAISE(ABORT, 'refused'); END;",
    )
    .expect("the previous shape");
    drop(raw);
    let table_is_there = || -> bool {
        let count: i64 = rusqlite::Connection::open(&path)
            .expect("the file opens")
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'attention_actions'",
                [],
                |row| row.get(0),
            )
            .expect("a count");
        count == 1
    };
    let stored_version = || -> i64 {
        rusqlite::Connection::open(&path)
            .expect("the file opens")
            .query_row("SELECT version FROM attention_schema", [], |row| row.get(0))
            .expect("a version")
    };

    let refused = Attention::open(&path, reading(1_000), &opener());
    assert!(
        refused.is_err(),
        "a bringing forward whose schema cannot be recorded is refused"
    );
    drop(refused);
    assert_eq!(stored_version(), 12, "the store is still at schema 12");
    assert!(
        !table_is_there(),
        "what the refused bringing forward made is not kept"
    );

    rusqlite::Connection::open(&path)
        .expect("the file opens")
        .execute_batch("DROP TRIGGER refuse_the_schema;")
        .expect("nothing refuses the write now");
    drop(Attention::open(&path, reading(2_000), &opener()).expect("the store is brought forward"));
    assert_eq!(
        stored_version(),
        kr_attention::store::SCHEMA_VERSION,
        "the same store is brought forward once nothing refuses the write"
    );
    assert!(table_is_there(), "and it has the table the step makes");
}

/// A store of schema 13 that holds an item of the rule for an action whose upstream result is
/// unknown, which a later release raises, is read by this build: it opens, lists the item with the
/// rule's word, and every opening writes the whole state again without losing it.
#[test]
fn a_store_that_holds_an_item_of_the_receipt_rule_is_read_listed_and_kept() {
    an_item_of_a_later_rule_is_read_listed_and_kept(
        "attention.receipt_uncertain",
        "the receipt rule",
        13,
    );
}

/// A store of schema 13 that holds an item of the rule for action results the host cannot read,
/// which a later release raises, is read by this build in the same way.
#[test]
fn a_store_that_holds_an_item_of_the_results_gap_rule_is_read_listed_and_kept() {
    an_item_of_a_later_rule_is_read_listed_and_kept(
        "attention.receipts_gap",
        "the results gap rule",
        13,
    );
}

/// A store of schema 14, which no release wrote and an earlier build read as it found it, that
/// holds an item of a workflow's notice rule, is brought forward: it opens, lists the item with the
/// rule's word, and every opening writes the whole state again without losing it.
#[test]
fn a_store_at_14_that_holds_an_item_of_the_automation_notice_rule_is_read_listed_and_kept() {
    an_item_of_a_later_rule_is_read_listed_and_kept(
        "attention.automation_notice",
        "the automation notice rule",
        14,
    );
}

/// A store that holds an item of the rule for an agent that waits for the person is read and kept,
/// at this build's schema as it stands and at schema 13 and 14 brought forward.
#[test]
fn a_store_that_holds_an_item_of_the_waiting_agent_rule_is_read_listed_and_kept() {
    for version in [13, 14, kr_attention::store::SCHEMA_VERSION] {
        an_item_of_a_later_rule_is_read_listed_and_kept(
            "attention.agent_waiting",
            "the waiting agent rule",
            version,
        );
    }
}

/// Writes the item of a rule a later release raises, named `rule` in the messages, into a store
/// that records schema `version` and opens it twice. The store is at this build's schema from the
/// first opening on.
fn an_item_of_a_later_rule_is_read_listed_and_kept(word: &str, rule: &str, version: i64) {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    let mut attention =
        Attention::open(&path, reading(0), &opener()).expect("the feature store opens");
    attention
        .apply(&failed(1, 1_000), reading(1_000))
        .expect("the store records the decision");
    drop(attention);
    // What a later release writes: the item of the rule it raises, in a store at schema 13.
    let raw = rusqlite::Connection::open(&path).expect("the file opens");
    raw.execute_batch(&format!(
        "UPDATE attention_items SET
             rule = '{word}',
             key = '{word}|' || substr(key, length('attention.command_failed|') + 1);
         UPDATE attention_schema SET version = {version};"
    ))
    .expect("the item of the later rule");
    drop(raw);

    for opening in 1..=2 {
        let opened = Attention::open(&path, reading(1_000 * (opening + 1)), &opener());
        assert!(
            opened.is_ok(),
            "opening {opening} of a store that holds an item of {rule}: {:?}",
            opened.as_ref().err()
        );
        let attention = opened.expect("the store opens");
        let listed: Vec<String> = owner_inbox(&attention)
            .iter()
            .map(|item| item.rule.as_str().to_owned())
            .collect();
        assert_eq!(
            listed,
            [word],
            "opening {opening} lists the item with {rule}'s word"
        );
        drop(attention);
        let stored: Vec<String> = {
            let raw = rusqlite::Connection::open(&path).expect("the file opens");
            let mut statement = raw
                .prepare("SELECT rule FROM attention_items")
                .expect("a statement");
            statement
                .query_map([], |row| row.get(0))
                .expect("the rows")
                .collect::<Result<_, _>>()
                .expect("the rules")
        };
        assert_eq!(
            stored,
            [word],
            "the write of opening {opening} keeps the item and its word"
        );
        let recorded: i64 = rusqlite::Connection::open(&path)
            .expect("the file opens")
            .query_row("SELECT version FROM attention_schema", [], |row| row.get(0))
            .expect("a version");
        assert_eq!(
            recorded,
            kr_attention::store::SCHEMA_VERSION,
            "opening {opening} leaves the store at this build's schema, found at {version}"
        );
    }
}

/// Makes a store with one item, closes it, and returns the directory, the path and a function that
/// runs a batch of SQL against the file, as a release of another schema would leave it.
fn a_store_with_one_item() -> (tempfile::TempDir, std::path::PathBuf) {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    let mut attention =
        Attention::open(&path, reading(0), &opener()).expect("the feature store opens");
    attention
        .apply(&failed(1, 1_000), reading(1_000))
        .expect("the store records the decision");
    drop(attention);
    (directory, path)
}

fn run_sql(path: &std::path::Path, sql: &str) {
    rusqlite::Connection::open(path)
        .expect("the file opens")
        .execute_batch(sql)
        .expect("the batch runs");
}

fn recorded_version(path: &std::path::Path) -> i64 {
    rusqlite::Connection::open(path)
        .expect("the file opens")
        .query_row("SELECT version FROM attention_schema", [], |row| row.get(0))
        .expect("a version")
}

/// A store at this build's schema with a row that names a rule this build does not know is refused
/// whole, on the rule, and left as it was found: nothing of it is read as a default rule or as no
/// row.
#[test]
fn a_store_with_a_row_of_an_unknown_rule_is_refused_whole_and_left_as_found() {
    let (_directory, path) = a_store_with_one_item();
    run_sql(
        &path,
        "UPDATE attention_items SET rule = 'attention.not_a_rule';",
    );
    assert!(matches!(
        Attention::open(&path, reading(2_000), &opener()),
        Err(kr_attention::Error::StoreUnreadable { field: "rule" })
    ));
    assert_eq!(
        recorded_version(&path),
        kr_attention::store::SCHEMA_VERSION,
        "the version is as found"
    );
    let held: String = rusqlite::Connection::open(&path)
        .expect("the file opens")
        .query_row("SELECT rule FROM attention_items", [], |row| row.get(0))
        .expect("the row");
    assert_eq!(held, "attention.not_a_rule", "and so is the row");
}

/// A failed command in session one at `sequence`, seen at `at_ms`: the same condition each time.
fn failed(sequence: u64, at_ms: u64) -> SourceEvent {
    in_session(
        session(1),
        AttentionSource::Receipts,
        sequence,
        at_ms,
        EventKind::CommandCompleted {
            session_id: session(1),
            command: "make".to_owned(),
            exit_code: 2,
        },
    )
}

/// A replay that finds the condition again while quiet hours hold its decision, after the
/// de-duplication window, keeps the time that decision was made: nothing decided it again, and the
/// release at the end of the hours is the end of that decision. The control: the same replay on a
/// decision nothing held is decided again at the next tick, and dated then.
#[test]
fn a_replay_that_finds_a_held_condition_again_keeps_the_time_of_the_held_decision() {
    let mut attention = engine();
    attention
        .set_quiet_hours(Some(quiet_over_noon()))
        .expect("the store records the window");
    attention
        .apply(&failed(1, 1_000), reading(1_000))
        .expect("the store records the decision");
    let decided = TimestampMs::new(NOON + 1_000);
    assert!(only_item(&attention).deferred);
    assert_eq!(only_item(&attention).decided_at_ms, Some(decided));

    // Longer than the de-duplication window later, inside the hours still.
    let later = 2 * DEDUPLICATION_WINDOW_MS;
    attention
        .rebuild(&[failed(2, later)], reading(later))
        .expect("the store replays the page");
    let held = only_item(&attention);
    assert!(held.deferred, "still held");
    assert_eq!(
        held.decided_at_ms,
        Some(decided),
        "a replay does not date a decision it did not make"
    );

    // The hours end: the held decision is released and keeps the time it was made at.
    let after = HostReading::new(boot(), 7_200_000, NOON + 7_200_000, true);
    let outcomes = attention
        .tick(after, &all_read)
        .expect("the store records the release");
    assert!(
        outcomes
            .iter()
            .any(|outcome| matches!(outcome, Outcome::Released { .. })),
        "released: {outcomes:?}"
    );
    assert_eq!(only_item(&attention).decided_at_ms, Some(decided));

    // The control: with no hours, the replayed repeat is decided again at the next tick.
    let mut attention = engine();
    attention
        .apply(&failed(1, 1_000), reading(1_000))
        .expect("the store records the decision");
    attention
        .rebuild(&[failed(2, later)], reading(later))
        .expect("the store replays the page");
    let outcomes = attention
        .tick(reading(later), &all_read)
        .expect("the store records the decision");
    assert!(
        outcomes
            .iter()
            .any(|outcome| matches!(outcome, Outcome::Notified { .. })),
        "decided again: {outcomes:?}"
    );
    assert_eq!(
        only_item(&attention).decided_at_ms,
        Some(TimestampMs::new(NOON + later)),
        "and dated when it was decided"
    );
}

/// A repeat that quiet hours hold back while the announcement before it has not been taken leaves
/// the time of that announcement alone, since that is the one a consumer is handed. The control: a
/// repeat nothing holds back is a new announcement, dated when it was decided.
#[test]
fn a_held_repeat_leaves_the_time_of_the_announcement_still_waiting_to_be_taken() {
    use kr_protocol::attention_rule::REMINDER_INTERVAL_MS;

    let mut attention = engine();
    attention
        .apply(&approval(session(1), 1, "req-1"), reading(1_000))
        .expect("the store records the decision");
    let first = TimestampMs::new(NOON + 1_000);
    assert_eq!(only_item(&attention).decided_at_ms, Some(first));
    attention
        .set_quiet_hours(Some(quiet_over_noon()))
        .expect("the store records the window");
    let repeat = 1_000 + REMINDER_INTERVAL_MS;
    let outcomes = attention
        .tick(reading(repeat), &all_read)
        .expect("the store records the decision");
    assert!(
        outcomes
            .iter()
            .any(|outcome| matches!(outcome, Outcome::Deferred { .. })),
        "the repeat is held: {outcomes:?}"
    );
    let held = only_item(&attention);
    assert_eq!(
        held.last_notified_ms,
        Some(TimestampMs::new(NOON + repeat)),
        "the last announcement moved"
    );
    assert_eq!(
        held.decided_at_ms,
        Some(first),
        "the announcement still to be taken keeps its own time"
    );

    // The control: with no hours, the repeat is its own announcement.
    let mut attention = engine();
    attention
        .apply(&approval(session(1), 1, "req-1"), reading(1_000))
        .expect("the store records the decision");
    attention
        .tick(reading(repeat), &all_read)
        .expect("the store records the decision");
    assert_eq!(
        only_item(&attention).decided_at_ms,
        Some(TimestampMs::new(NOON + repeat))
    );
}

/// The privacy state a decision was made under is stamped on it, kept through the release quiet
/// hours give it and through a replay that finds the condition again, and written to the store and
/// read back. A reading that says nothing stamps nothing. The control: a decision made later under
/// another state carries that one.
#[test]
fn a_decision_keeps_the_privacy_state_it_was_made_under() {
    use kr_attention::PrivacyStamp;

    let private = PrivacyStamp {
        generation: 3,
        private: true,
    };
    let directory = tempfile::tempdir().expect("a temporary directory");
    let path = directory.path().join("attention.db");
    let mut attention =
        Attention::open(&path, reading(0), &opener()).expect("the feature store opens");
    attention
        .set_quiet_hours(Some(quiet_over_noon()))
        .expect("the store records the window");
    attention
        .apply(&failed(1, 1_000), reading(1_000).under(private))
        .expect("the store records the decision");
    assert!(only_item(&attention).deferred);
    assert_eq!(only_item(&attention).decided_privacy, Some(private));

    // A replay under another state, after the window, does not restamp a decision it did not make.
    let later = 2 * DEDUPLICATION_WINDOW_MS;
    let normal = PrivacyStamp {
        generation: 4,
        private: false,
    };
    attention
        .rebuild(&[failed(2, later)], reading(later).under(normal))
        .expect("the store replays the page");
    assert_eq!(only_item(&attention).decided_privacy, Some(private));

    // It is written down and read back.
    drop(attention);
    let mut attention =
        Attention::open(&path, reading(2_000), &opener()).expect("the feature store opens");
    assert_eq!(only_item(&attention).decided_privacy, Some(private));

    // The release at the end of the hours is the end of that decision, and keeps its state.
    let after = HostReading::new(boot(), 7_200_000, NOON + 7_200_000, true).under(normal);
    attention
        .tick(after, &all_read)
        .expect("the store records the release");
    assert!(!only_item(&attention).deferred);
    assert_eq!(only_item(&attention).decided_privacy, Some(private));

    // The control: a decision made later under another state carries that one, and a reading that
    // says nothing stamps nothing.
    let mut attention = engine();
    attention
        .apply(&failed(1, 1_000), reading(1_000).under(normal))
        .expect("the store records the decision");
    assert_eq!(only_item(&attention).decided_privacy, Some(normal));
    let mut attention = engine();
    attention
        .apply(&failed(1, 1_000), reading(1_000))
        .expect("the store records the decision");
    assert_eq!(only_item(&attention).decided_privacy, None);
}

/// A decision held back by quiet hours over an announcement decided before it and not yet taken
/// keeps that announcement's privacy state with its time, whatever state the held decision was
/// made under: one of the two is the decision the release will hand over, and a consumer that
/// produces only under the generation in force drops both when that generation has moved on, where
/// a stamp of the later state would let an earlier generation's announcement pass for a later one's.
/// The control: when the earlier announcement has been taken and settled, the held decision takes
/// the state it was made under.
#[test]
fn a_decision_held_over_an_untaken_one_keeps_the_privacy_state_of_the_one_before_it() {
    use kr_attention::PrivacyStamp;
    use kr_protocol::attention_rule::REMINDER_INTERVAL_MS;

    let normal = PrivacyStamp {
        generation: 2,
        private: false,
    };
    let private = PrivacyStamp {
        generation: 3,
        private: true,
    };
    for settled in [false, true] {
        for during in [private, normal] {
            let mut attention = engine();
            attention
                .apply(
                    &approval(session(1), 1, "req-1"),
                    reading(1_000).under(normal),
                )
                .expect("the store records the decision");
            if settled {
                let taken = attention
                    .take_announcements(&|_| true)
                    .expect("the announcements are read");
                let identities: Vec<_> = taken
                    .iter()
                    .map(|announcement| (announcement.key.clone(), announcement.number))
                    .collect();
                assert_eq!(identities.len(), 1, "one announcement waits to be taken");
                attention
                    .settle_announcements(&identities)
                    .expect("the announcement is settled");
            }
            attention
                .set_quiet_hours(Some(quiet_over_noon()))
                .expect("the store records the window");
            let repeat = 1_000 + REMINDER_INTERVAL_MS;
            attention
                .tick(reading(repeat).under(during), &all_read)
                .expect("the store records the decision");
            let held = only_item(&attention);
            assert!(held.deferred, "the repeat is held");
            assert_eq!(
                held.decided_privacy,
                Some(if settled { during } else { normal }),
                "decided during {during:?}, the earlier one settled {settled}"
            );
        }
    }
}

/// A release does not date a decision that nothing recorded a time for: such a row, which only a
/// store from before the time of decision was kept can hold, stays without a time and a privacy
/// state through the release, so that a consumer treats it as one that may have been decided while
/// privacy mode was on and not as one decided at the release. The control: a decision whose time
/// was recorded keeps its time and its state through the same release.
#[test]
fn a_release_leaves_a_decision_nothing_recorded_a_time_for_without_one() {
    use kr_attention::PrivacyStamp;

    let private = PrivacyStamp {
        generation: 3,
        private: true,
    };
    let normal = PrivacyStamp {
        generation: 4,
        private: false,
    };
    for recorded in [true, false] {
        let directory = tempfile::tempdir().expect("a temporary directory");
        let path = directory.path().join("attention.db");
        let mut attention =
            Attention::open(&path, reading(0), &opener()).expect("the feature store opens");
        attention
            .set_quiet_hours(Some(quiet_over_noon()))
            .expect("the store records the window");
        attention
            .apply(
                &approval(session(1), 1, "req-1"),
                reading(1_000).under(private),
            )
            .expect("the store records the decision");
        assert!(only_item(&attention).deferred, "quiet hours hold it back");
        drop(attention);
        if !recorded {
            // The row a store from before the time of decision was kept leaves for a decision whose
            // last announcement time had been cleared.
            let raw = rusqlite::Connection::open(&path).expect("the file opens");
            raw.execute_batch(
                "UPDATE attention_items
                 SET decided_at_ms = NULL, decided_generation = NULL, decided_private = NULL;",
            )
            .expect("a row with no decision recorded");
        }
        let mut attention =
            Attention::open(&path, reading(2_000), &opener()).expect("the feature store opens");
        let after = HostReading::new(boot(), 7_200_000, NOON + 7_200_000, true).under(normal);
        attention
            .tick(after, &all_read)
            .expect("the store records the release");
        let released = only_item(&attention);
        assert!(!released.deferred, "the hours have ended");
        if recorded {
            assert_eq!(
                released.decided_at_ms,
                Some(TimestampMs::new(NOON + 1_000)),
                "the control keeps its time"
            );
            assert_eq!(
                released.decided_privacy,
                Some(private),
                "and its state, not the release's"
            );
        } else {
            assert_eq!(released.decided_at_ms, None, "no time is made up");
            assert_eq!(released.decided_privacy, None, "and no state");
        }
    }
}

/// KR-REQ-09.07: a store that cannot be looked for is not read as one that holds nothing. A store
/// that is not there holds no record, and a path that cannot be read is another answer.
#[test]
fn a_store_that_cannot_be_looked_for_is_not_read_as_one_that_holds_nothing() {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let owner = actor("local:1000");
    assert!(
        !Attention::holds_action(directory.path().join("absent.sqlite3"), &owner, "action")
            .expect("a store that is not there holds none")
    );

    // A name no platform can look up: the path cannot be read, though nothing is there either.
    assert!(
        Attention::holds_action(
            directory.path().join("attention\0.sqlite3"),
            &owner,
            "action"
        )
        .is_err(),
        "a path that cannot be looked for is not a store that holds nothing"
    );
}
