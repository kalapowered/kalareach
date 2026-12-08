//! The quiet item rule of the attention engine: an inbox entry for an item a program of a session
//! offered the owner's phone, which is never announced, never reminded about, shown only to a
//! paired owner device that selected the item capability, capped at ten live entries, and ended
//! with the item, with its session and while privacy mode is on.

use std::collections::BTreeSet;

use kr_attention::engine::Outcome;
use kr_attention::event::{EventCursor, EventKind, SourceEvent};
use kr_attention::time::BootMark;
use kr_attention::{
    Attention, Claimant, Content, DeviceScope, HostReading, Liveness, Origin, PrivacyStamp, Viewer,
};
use kr_protocol::attention::{
    AttentionItem, AttentionReadParams, AttentionRule, AttentionSource, IDLE_REMINDER_MS,
};
use kr_protocol::attention_rule::{QUIET_ITEM_ENTRY_CAP, REMINDER_INTERVAL_MS};
use kr_protocol::identity::{ProcessStartIdentity, ProcessStartSource};
use kr_protocol::ids::{ActorId, ChangeSetId, GrantId, QuestionId, SessionId};
use kr_protocol::scalars::{Nullable, TimestampMs, U64, Uuid};

/// A wall-clock moment at noon UTC, as the other attention cases use.
const NOON: u64 = 12 * 60 * 60 * 1_000;

/// A day, which is longer than any timer the engine keeps for an entry.
const A_DAY_MS: u64 = 24 * 60 * 60 * 1_000;

fn actor() -> ActorId {
    ActorId::new("local:501").expect("an actor identifier")
}

fn session(byte: u8) -> SessionId {
    SessionId::new(Uuid::from_bytes([byte; 16]))
}

/// One question per index, distinct however many are asked for.
fn question(index: usize) -> QuestionId {
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&u64::try_from(index).expect("a small index").to_be_bytes());
    QuestionId::new(Uuid::from_bytes(bytes))
}

fn reading(continuous_ms: u64) -> HostReading {
    HostReading::new(
        BootMark::from_bytes([7; 16]),
        continuous_ms,
        NOON + continuous_ms,
        true,
    )
}

/// A reading taken while privacy mode is on, or after it was turned off again.
fn reading_in_privacy_mode(continuous_ms: u64, private: bool) -> HostReading {
    reading(continuous_ms).under(PrivacyStamp {
        generation: 3,
        private,
    })
}

fn unknown(_: &ProcessStartIdentity) -> Liveness {
    Liveness::Unknown
}

const UNKNOWN: &dyn Fn(&ProcessStartIdentity) -> Liveness = &unknown;

fn engine() -> Attention {
    let opener = Claimant::new(
        ProcessStartIdentity::new(1, ProcessStartSource::LinuxProcStat, 1_001),
        UNKNOWN,
    );
    Attention::in_memory(reading(0), &opener).expect("an in-memory feature store")
}

/// The record of the first item of a session, as the controller turns the worker's record.
fn item_pending(sequence: u64, at_ms: u64, id: QuestionId) -> SourceEvent {
    SourceEvent::new(
        EventCursor::in_session(session(1), AttentionSource::Questions, sequence),
        TimestampMs::new(NOON + at_ms),
        EventKind::ItemPending {
            question_id: id,
            session_id: session(1),
        },
    )
}

fn item_resolved(sequence: u64, at_ms: u64, id: QuestionId) -> SourceEvent {
    SourceEvent::new(
        EventCursor::in_session(session(1), AttentionSource::Questions, sequence),
        TimestampMs::new(NOON + at_ms),
        EventKind::QuestionResolved {
            question_id: id,
            session_id: session(1),
            answered: false,
        },
    )
}

fn all_sessions(_: SessionId) -> bool {
    true
}

fn no_floor(_: ChangeSetId) -> Option<u64> {
    None
}

fn holds_nothing(_: ChangeSetId, _: u64) -> bool {
    false
}

const ALL_SESSIONS: &dyn Fn(SessionId) -> bool = &all_sessions;
const NO_FLOOR: &dyn Fn(ChangeSetId) -> Option<u64> = &no_floor;
const HOLDS_NOTHING: &dyn Fn(ChangeSetId, u64) -> bool = &holds_nothing;

/// A paired device whose grant admits every session and reaches all of its history.
fn a_device(items_readable: bool) -> Viewer<'static> {
    Viewer::Device(DeviceScope {
        grant_id: GrantId::new(Uuid::from_bytes([1; 16])),
        session_view: true,
        automation_manage: false,
        host_manage: true,
        items_readable,
        admits_session: ALL_SESSIONS,
        history_from_ms: 0,
        change_set_floor: NO_FLOOR,
        change_set_holds: HOLDS_NOTHING,
    })
}

fn page() -> AttentionReadParams {
    AttentionReadParams {
        session_id: Nullable::null(),
        include_acknowledged: true,
        max_items: U64::new(50),
        after: Nullable::null(),
    }
}

fn entries(attention: &Attention, viewer: &Viewer<'_>) -> Vec<AttentionItem> {
    attention
        .inbox(&actor(), viewer, true)
        .expect("the store is this owner's")
        .into_iter()
        .filter(|item| item.rule == AttentionRule::QuietItem)
        .collect()
}

fn raised_rules(outcomes: &[Outcome]) -> BTreeSet<AttentionRule> {
    outcomes
        .iter()
        .filter_map(|outcome| match outcome {
            Outcome::Raised { rule, .. } => Some(*rule),
            _ => None,
        })
        .collect()
}

/// Whether any outcome says that something was announced, deferred or released.
fn announces_anything(outcomes: &[Outcome]) -> bool {
    outcomes.iter().any(|outcome| {
        matches!(
            outcome,
            Outcome::Notified { .. } | Outcome::Deferred { .. } | Outcome::Released { .. }
        )
    })
}

#[test]
fn an_item_is_an_entry_that_is_never_announced_and_never_reminded_about() {
    let mut attention = engine();
    let first = attention
        .apply(&item_pending(1, 1_000, question(1)), reading(1_000))
        .expect("the store records the decision");
    assert_eq!(
        raised_rules(&first),
        BTreeSet::from([AttentionRule::QuietItem]),
        "the item raised its entry and nothing beside it"
    );
    assert!(!announces_anything(&first), "{first:?}");
    assert!(
        attention
            .take_announcements(&|_| true)
            .expect("the store is this owner's")
            .is_empty(),
        "nothing is handed to a delivery consumer"
    );

    // The timers the engine keeps for a question, at every moment that one would fire, and a
    // day beyond them: an entry is not announced again, not reminded about and not climbed.
    let mut at = 1_000;
    for step in [
        REMINDER_INTERVAL_MS,
        IDLE_REMINDER_MS,
        IDLE_REMINDER_MS + REMINDER_INTERVAL_MS,
        A_DAY_MS,
    ] {
        at += step;
        let outcomes = attention
            .tick(reading(at), &|_: &Origin| Some(u64::MAX))
            .expect("the store records the decision");
        assert!(outcomes.is_empty(), "a tick after {at} ms: {outcomes:?}");
        assert!(
            attention
                .take_announcements(&|_| true)
                .expect("the store is this owner's")
                .is_empty(),
            "no announcement after {at} ms"
        );
    }
    assert_eq!(
        attention
            .next_deadline_of(&Origin::Session(session(1)), reading(at))
            .expect("the store is this owner's"),
        None,
        "an entry that is never announced has no timer, so the maintenance loop is not kept awake"
    );
}

#[test]
fn an_entry_that_is_a_repeat_is_not_announced_either() {
    let mut attention = engine();
    attention
        .apply(&item_pending(1, 1_000, question(1)), reading(1_000))
        .expect("the store records the decision");
    let again = attention
        .apply(&item_pending(2, 2_000, question(1)), reading(2_000))
        .expect("the store records the decision");
    assert!(!announces_anything(&again), "{again:?}");
    assert_eq!(entries(&attention, &a_device(true)).len(), 1);
}

#[test]
fn only_a_paired_device_that_selected_the_item_capability_is_shown_an_entry() {
    let mut attention = engine();
    attention
        .apply(&item_pending(1, 1_000, question(1)), reading(1_000))
        .expect("the store records the decision");

    assert_eq!(entries(&attention, &a_device(true)).len(), 1, "the reader");
    assert!(
        entries(&attention, &a_device(false)).is_empty(),
        "a device whose connection did not select the capability"
    );
    assert!(
        entries(&attention, &Viewer::Owner).is_empty(),
        "the owner at this machine is a local caller and is shown none"
    );

    // The page a device reads does not count, list or page over what it may not be shown.
    for viewer in [a_device(false), Viewer::Owner] {
        let read = attention
            .read(
                &actor(),
                &viewer,
                &page(),
                reading(1_000),
                Content::Narrowed,
            )
            .expect("the store is this owner's");
        assert!(
            read.result.items.is_empty() && !read.result.more,
            "{:?}",
            read.result.items
        );
    }
    let read = attention
        .read(
            &actor(),
            &a_device(true),
            &page(),
            reading(1_000),
            Content::Narrowed,
        )
        .expect("the store is this owner's");
    assert_eq!(read.result.items.len(), 1);
    assert!(
        read.result.items[0].summary.0.is_none(),
        "the entry holds no words: the phone reads the item by its identifier"
    );
}

#[test]
fn a_host_shows_at_most_ten_entries_and_an_ended_item_makes_room() {
    let mut attention = engine();
    let mut at = 1_000;
    for index in 0..QUIET_ITEM_ENTRY_CAP {
        at += 10;
        let outcomes = attention
            .apply(
                &item_pending(
                    u64::try_from(index).expect("a small index") + 1,
                    at,
                    question(index + 1),
                ),
                reading(at),
            )
            .expect("the store records the decision");
        assert_eq!(
            raised_rules(&outcomes),
            BTreeSet::from([AttentionRule::QuietItem]),
            "item {index} is shown"
        );
    }
    assert_eq!(
        entries(&attention, &a_device(true)).len(),
        QUIET_ITEM_ENTRY_CAP
    );

    // One over the cap raises no entry; the item itself still ends by its own clock at the worker.
    at += 10;
    let over = attention
        .apply(
            &item_pending(
                u64::try_from(QUIET_ITEM_ENTRY_CAP).expect("a small number") + 1,
                at,
                question(QUIET_ITEM_ENTRY_CAP + 1),
            ),
            reading(at),
        )
        .expect("the store records the decision");
    assert!(raised_rules(&over).is_empty(), "{over:?}");
    assert_eq!(
        entries(&attention, &a_device(true)).len(),
        QUIET_ITEM_ENTRY_CAP
    );

    // The count is the count of live entries, so ending one makes room for the next.
    at += 10;
    attention
        .apply(
            &item_resolved(
                u64::try_from(QUIET_ITEM_ENTRY_CAP).expect("a small number") + 2,
                at,
                question(1),
            ),
            reading(at),
        )
        .expect("the store records the decision");
    assert_eq!(
        entries(&attention, &a_device(true)).len(),
        QUIET_ITEM_ENTRY_CAP - 1
    );
    at += 10;
    let next = attention
        .apply(
            &item_pending(
                u64::try_from(QUIET_ITEM_ENTRY_CAP).expect("a small number") + 3,
                at,
                question(QUIET_ITEM_ENTRY_CAP + 2),
            ),
            reading(at),
        )
        .expect("the store records the decision");
    assert_eq!(
        raised_rules(&next),
        BTreeSet::from([AttentionRule::QuietItem])
    );
    assert_eq!(
        entries(&attention, &a_device(true)).len(),
        QUIET_ITEM_ENTRY_CAP
    );
}

#[test]
fn an_entry_ends_when_its_item_is_cancelled_or_expires() {
    let mut attention = engine();
    attention
        .apply(&item_pending(1, 1_000, question(1)), reading(1_000))
        .expect("the store records the decision");
    let ended = attention
        .apply(&item_resolved(2, 2_000, question(1)), reading(2_000))
        .expect("the store records the decision");
    assert!(
        ended
            .iter()
            .any(|outcome| matches!(outcome, Outcome::Resolved { .. })),
        "{ended:?}"
    );
    assert!(entries(&attention, &a_device(true)).is_empty());
}

#[test]
fn an_entry_ends_with_its_session() {
    let mut attention = engine();
    attention
        .apply(&item_pending(1, 1_000, question(1)), reading(1_000))
        .expect("the store records the decision");
    let closed = attention
        .finalise(session(1), reading(2_000))
        .expect("the store records the closure");
    assert!(
        closed
            .iter()
            .any(|outcome| matches!(outcome, Outcome::Ended { .. })),
        "{closed:?}"
    );
    assert!(entries(&attention, &a_device(true)).is_empty());
}

#[test]
fn every_entry_ends_while_privacy_mode_is_on_and_none_is_raised_then() {
    let mut attention = engine();
    for number in 1..=3_u64 {
        let at = 1_000 + 10 * number;
        attention
            .apply(
                &item_pending(
                    number,
                    at,
                    question(usize::try_from(number).expect("a small number")),
                ),
                reading(at),
            )
            .expect("the store records the decision");
    }
    assert_eq!(entries(&attention, &a_device(true)).len(), 3);

    // A pass that reads privacy mode off changes nothing; the pass that reads it on ends all.
    let off = attention
        .tick(reading_in_privacy_mode(5_000, false), &|_: &Origin| {
            Some(u64::MAX)
        })
        .expect("the store records the decision");
    assert!(off.is_empty(), "{off:?}");
    let on = attention
        .tick(reading_in_privacy_mode(6_000, true), &|_: &Origin| {
            Some(u64::MAX)
        })
        .expect("the store records the decision");
    assert_eq!(
        on.iter()
            .filter(|outcome| matches!(outcome, Outcome::Ended { .. }))
            .count(),
        3,
        "{on:?}"
    );
    assert!(entries(&attention, &a_device(true)).is_empty());

    // A record that reaches the engine while the mode is on raises nothing, so an entry cannot
    // come back after it was ended: the mode ends the item at the worker as well.
    let late = attention
        .apply(
            &item_pending(4, 7_000, question(9)),
            reading_in_privacy_mode(7_000, true),
        )
        .expect("the store records the decision");
    assert!(raised_rules(&late).is_empty(), "{late:?}");
    assert!(entries(&attention, &a_device(true)).is_empty());
}
