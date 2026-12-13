//! The worker's observation lane keeps promises that no timing of a running worker can show
//! deterministically: what it lost comes with the entry it hands over, older than that entry; and
//! the runtime's words are withheld once privacy mode has stood on the connection that carries
//! them, or a component on it was handed something made in privacy mode.
//!
//! The first is what keeps a component from being offered an entry newer than a loss before the
//! fresh snapshot the loss owes it, and an entry older than a loss from being offered after the
//! snapshot the loss owes. The second is what keeps words a component made from what it was handed
//! in privacy mode from reaching a report, however late they are read. Both are decided at the
//! lane's own interface, and the cases in kr-controller's `plugin_observation` show the same lane
//! at work in a running worker.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use kr_plugin_service::client::RegistrationNo;
use kr_protocol::ids::{
    ApplicationInstanceId, BrokerBindingId, PluginId, PublisherId, SourceEventHandle,
};
use kr_protocol::scalars::{Digest256, Uuid};
use kr_worker::broker::PackageIdentity;
use kr_worker::broker::observation::{
    CHECKPOINT_EVERY, CheckpointTicket, Entry, Finish, NativeFrame, NotRestored, ObservationLane,
    ObservationPrivacy, Offer, Outage, PROOF_WAIT, QUIET_BEFORE_CHECKPOINT, Sent, Stepped, Tally,
    Ticket, View, dropped_note,
};
use kr_worker::broker::window::{
    Broken, Cursor, FIXED_BYTES, Held, Hole, NoRestore, Place, Stream, WINDOWS_BYTES,
};
use kr_worker::privacy::{PrivacyGeneration, PrivacySubsystem};

/// The registration number the client minted for a registration that a case makes ready.
fn registration(number: u64) -> RegistrationNo {
    RegistrationNo::for_tests(number)
}

/// A span of terminal output of `bytes` bytes.
fn span(bytes: usize) -> Arc<Vec<u8>> {
    Arc::new(vec![b'x'; bytes])
}

/// KR-REQ-11.38: what the lane lost comes with the entry it hands over, and it is older than that
/// entry. The pump applies the loss, and takes the snapshot the loss owes, before it offers the
/// entry; what is lost while it does is newer than the entry in hand and comes with the next one.
/// The lane is never left holding entries it will not hand over because it has lost something.
#[test]
fn kr_req_11_38_what_the_lane_lost_comes_with_the_entry_and_is_older_than_it() {
    let lane = ObservationLane::new();
    lane.set_wanted(false, true);
    // Five of a mebibyte into a lane that holds four: the two oldest are lost to make room.
    for _ in 0..5 {
        lane.push_terminal(&span(1024 * 1024), 1);
    }
    let first = lane.take();
    let loss = first.loss.expect("the loss comes with the entry");
    let entry = first
        .entry
        .expect("the lane hands over what it still holds");
    assert_eq!(loss.terminal.events, 2);
    assert_eq!(
        entry.seq(),
        loss.terminal.events,
        "what was lost is exactly what is older than the entry"
    );
    assert_eq!(lane.account().evicted.events, 2);

    // Lost while the entry is in hand: newer than it, so it comes with the next entry.
    for _ in 0..5 {
        lane.push_terminal(&span(1024 * 1024), 2);
    }
    lane.finish(&entry);
    let second = lane.take();
    let later = second
        .loss
        .expect("what was lost since comes with the next");
    let next = second
        .entry
        .expect("an entry is handed over while the lane loses");
    assert!(next.seq() > entry.seq());
    assert_eq!(
        later.terminal.events,
        next.seq() - entry.seq() - 1,
        "every entry between the two was lost, and none was handed over"
    );
    lane.finish(&next);
}

/// A request the upstream is waiting on, of `bytes` bytes: an entry the lane never loses for room.
fn request(bytes: usize) -> NativeFrame {
    NativeFrame {
        instance: ApplicationInstanceId::new(Uuid::from_bytes([3; 16])),
        package: PackageIdentity {
            plugin_id: PluginId::new("kalareach.codex").expect("a plugin identifier"),
            publisher_id: PublisherId::new("kalareach").expect("a publisher identifier"),
            package_digest: Digest256::from_bytes([5; 32]),
        },
        handle: None,
        request_id: Some("request-1".to_owned()),
        recorded: None,
        bytes: Arc::from(vec![b'r'; bytes]),
    }
}

/// KR-REQ-11.38: a loss goes with the first entry that is newer than it, and waits for one where
/// none is. The lane loses ordinary entries before it loses a request, and refuses an entry larger
/// than itself whatever waits, so a loss can be newer than a request that waits, and the pump must
/// offer that request before it applies such a loss and takes the snapshot the loss owes, not after.
///
/// Three runs, each ending with the lane empty. A request fills the lane and an ordinary entry that
/// does not fit is lost after it: the request comes alone, then the loss. An ordinary entry is pushed
/// out by a request and another does not fit beside it: the first loss comes with the request, the
/// second after it. An entry larger than the lane is refused while an ordinary entry and a request
/// wait, and a later entry pushes the ordinary entry out: what was pushed out comes with the
/// request, what was refused with the entry pushed after it, though the refusal came first.
#[test]
fn kr_req_11_38_a_loss_goes_with_the_first_entry_newer_than_it() {
    const MIB: usize = 1024 * 1024;
    let lane = ObservationLane::new();
    lane.set_wanted(true, true);

    // The request holds three of the lane's four mebibytes, and two more do not fit beside it.
    lane.push_native(request(3 * MIB), 1);
    lane.push_terminal(&span(2 * MIB), 2);
    let first = lane.take();
    assert!(
        first.loss.is_none(),
        "the ordinary entry was lost after the request was pushed: {:?}",
        first.loss
    );
    let waiting = first.entry.expect("the request waits to be handed over");
    assert!(waiting.is_authoritative());
    lane.finish(&waiting);
    let second = lane.take();
    let lost = second
        .loss
        .expect("the loss is handed over once nothing older waits");
    assert_eq!(lost.terminal.events, 1);
    assert!(second.entry.is_none());

    // A request that pushes an ordinary entry out, and then an ordinary entry that does not fit
    // beside it: the first loss is older than the request and comes with it, the second is newer and
    // comes after it.
    lane.push_terminal(&span(3 * MIB), 3);
    lane.push_native(request(2 * MIB), 4);
    lane.push_terminal(&span(3 * MIB), 5);
    let third = lane.take();
    let older = third
        .loss
        .expect("what was pushed out before the request comes with it");
    assert_eq!(older.terminal.events, 1, "{older:?}");
    let handed = third.entry.expect("the request is handed over");
    assert!(handed.is_authoritative());
    lane.finish(&handed);
    let fourth = lane.take();
    let newer = fourth
        .loss
        .expect("what was lost after the request comes after it");
    assert_eq!(newer.terminal.events, 1, "{newer:?}");
    assert!(fourth.entry.is_none());

    // An entry larger than the lane is refused while an ordinary entry and a request wait, and the
    // next entry pushes the ordinary one out. The refusal is the newer loss though it came first.
    lane.push_terminal(&span(3 * MIB), 6);
    lane.push_native(request(MIB / 2), 7);
    lane.push_terminal(&span(5 * MIB), 8);
    lane.push_terminal(&span(MIB), 9);
    let fifth = lane.take();
    let pushed_out = fifth
        .loss
        .expect("the entry pushed out comes with the request");
    assert_eq!(pushed_out.terminal.events, 1, "{pushed_out:?}");
    assert!(pushed_out.terminal.bytes < 4 * MIB as u64, "{pushed_out:?}");
    let request_handed = fifth.entry.expect("the request is handed over");
    assert!(request_handed.is_authoritative());
    lane.finish(&request_handed);
    let sixth = lane.take();
    let refused = sixth
        .loss
        .expect("the refusal comes with the entry pushed after it");
    assert_eq!(refused.terminal.events, 1, "{refused:?}");
    assert!(refused.terminal.bytes > 4 * MIB as u64, "{refused:?}");
    let last = sixth
        .entry
        .expect("the entry pushed after the refusal is handed over");
    assert!(!last.is_authoritative());
    lane.finish(&last);
    let seventh = lane.take();
    assert!(seventh.loss.is_none() && seventh.entry.is_none());
}

/// KR-REQ-24.27: the runtime's words are withheld once privacy mode has been on since the link made
/// the connection, however privacy mode stands later, and until the link makes another; a connection
/// made while privacy mode is on is withheld from its start.
#[test]
fn kr_req_24_27_the_runtimes_words_are_withheld_for_the_life_of_a_connection_privacy_mode_has_stood_on()
 {
    let lane = ObservationLane::new();
    lane.began_connection();
    assert!(!lane.words_withheld(), "no privacy mode, no withholding");

    lane.set_private(true);
    assert!(lane.words_withheld());
    lane.set_private(false);
    assert!(
        lane.words_withheld(),
        "a notice read after privacy mode ended can describe what was handed over while it stood"
    );

    lane.began_connection();
    assert!(
        !lane.words_withheld(),
        "a new connection carries no old notice"
    );

    lane.set_private(true);
    lane.began_connection();
    assert!(
        lane.words_withheld(),
        "a connection made in privacy mode is withheld from its start"
    );
    lane.set_private(false);
    assert!(lane.words_withheld());
    lane.began_connection();
    assert!(!lane.words_withheld());

    // Handing a component something made in privacy mode taints the connection it goes on, however
    // the pump and the link interleaved: the pump may have read what it needed before the link made
    // this connection, and hands the entry over after.
    lane.expose(binding_of(1), true);
    assert!(
        lane.words_withheld(),
        "private content reached a connection that was not withheld"
    );
    lane.began_connection();
    lane.expose(binding_of(1), false);
    assert!(
        !lane.words_withheld(),
        "a hand-over of something not made in privacy mode, with it off, withholds nothing"
    );
}

/// An upstream frame nobody is waiting on, of `bytes` bytes.
fn news(bytes: usize) -> NativeFrame {
    NativeFrame {
        request_id: None,
        ..request(bytes)
    }
}

fn binding_of(byte: u8) -> BrokerBindingId {
    BrokerBindingId::new(Uuid::from_bytes([byte; 16]))
}

/// KR-REQ-24.24: a component that starts again holds nothing of what an earlier one missed, so the
/// loss the view held and the snapshot it owed are gone, and what the lane lost since is counted in
/// the outage instead.
#[test]
fn kr_req_24_24_a_component_that_starts_again_owes_no_snapshot_for_what_the_earlier_one_missed() {
    let lane = ObservationLane::new();
    let binding = binding_of(21);
    lane.began_connection();
    let ticket = lane.set_ready(binding, lane.connection(), registration(1));
    lane.lose(&ticket, "an observation was passed over".to_owned());
    assert_eq!(lane.view(binding).and_then(|view| view.owes()), Some(1));

    lane.all_not_ready();
    lane.began_connection();
    lane.set_ready_for_rebuild(binding, lane.connection(), registration(2), 0, 0);
    let view = lane.view(binding).expect("the view stays");
    assert_eq!(view.owes(), None, "a fresh component owes a snapshot");
    assert_eq!(view.loss_note, None);
    assert!(view.ready && view.rebuild_owed);
    assert!(lane.owing(tokio::time::Instant::now()).is_empty());
}

/// KR-REQ-24.24: a binding is registered again, and not for the first time, only while the lane
/// holds a view of it that was ever ready. A view the lane forgot is a first registration.
#[test]
fn kr_req_24_24_a_binding_the_lane_forgot_registers_as_a_first_one() {
    let lane = ObservationLane::new();
    let binding = binding_of(22);
    assert!(!lane.has_been_ready(binding));
    lane.began_connection();
    lane.set_ready(binding, lane.connection(), registration(1));
    assert!(lane.has_been_ready(binding));
    lane.all_not_ready();
    assert!(
        lane.has_been_ready(binding),
        "a runtime lost made the next registration a first one"
    );
    lane.forget(binding);
    assert!(!lane.has_been_ready(binding));
}

/// KR-REQ-24.24: what the pump takes off the lane for a binding whose runtime is away, or whose
/// baseline is owed, is counted by its payload bytes (not the lane's cost for the entry), a request
/// is not counted, and a binding that was never ready is counted nothing.
#[test]
fn kr_req_24_24_what_is_taken_while_the_runtime_is_away_is_counted_by_its_payload_bytes() {
    let lane = ObservationLane::new();
    lane.set_wanted(true, true);
    let binding = binding_of(23);
    let never = binding_of(24);
    lane.began_connection();
    lane.set_ready(binding, lane.connection(), registration(1));
    lane.all_not_ready();
    for _ in 0..3 {
        lane.push_native(news(100), 1);
    }
    lane.push_native(request(400), 1);
    for _ in 0..2 {
        lane.push_terminal(&span(500), 1);
    }
    while let Some(entry) = lane.take().entry {
        let decided = lane.offerable(binding, &entry);
        assert_eq!(
            decided,
            if entry.is_authoritative() {
                Offer::Skip
            } else {
                Offer::Counted
            }
        );
        assert_eq!(lane.offerable(never, &entry), Offer::Skip);
        lane.finish(&entry);
    }
    // Counted in the outage, and so nothing to tell the binding.
    assert!(!lane.dropped(
        binding,
        &[(
            Stream::Native,
            Tally {
                events: 2,
                bytes: 456,
                ..Tally::default()
            }
        )]
    ));
    // A binding with no view is counted nothing and has nothing to tell.
    assert!(!lane.dropped(
        never,
        &[(
            Stream::Native,
            Tally {
                events: 1,
                bytes: 10,
                ..Tally::default()
            }
        )]
    ));
    assert!(lane.view(never).is_none());

    lane.began_connection();
    lane.set_ready_for_rebuild(binding, lane.connection(), registration(2), 8, 1);
    let outage = lane.view(binding).expect("the view stays").outage;
    assert_eq!(
        outage,
        Outage {
            passed: Tally {
                events: 3,
                bytes: 300,
                ..Tally::default()
            },
            terminal: Tally {
                events: 2,
                bytes: 1000,
                ..Tally::default()
            },
            dropped: Tally {
                events: 2,
                bytes: 200,
                ..Tally::default()
            },
            decode_queued: 8,
            decode_full: 1,
            ..Outage::default()
        }
    );
}

/// KR-REQ-24.24: the baseline is read after every entry older than the component's view has been
/// taken and counted, and before the first entry at or after it is offered, and not while the
/// binding is passed over for a time.
#[test]
fn kr_req_24_24_a_baseline_comes_after_the_older_entries_and_before_the_first_newer_one() {
    let lane = ObservationLane::new();
    lane.set_wanted(true, true);
    let binding = binding_of(25);
    let now = tokio::time::Instant::now();
    lane.began_connection();
    lane.set_ready(binding, lane.connection(), registration(1));
    lane.all_not_ready();
    lane.push_terminal(&span(10), 1);
    lane.push_terminal(&span(10), 1);
    lane.began_connection();
    let ticket = lane.set_ready_for_rebuild(binding, lane.connection(), registration(2), 0, 0);
    assert_eq!(ticket.binding(), binding);
    assert_eq!(ticket.number(), registration(2));
    lane.push_terminal(&span(10), 1);
    let due = |entry: Option<u64>| lane.rebuilds_due(entry, now);
    assert!(
        due(Some(0)).is_empty() && due(Some(1)).is_empty(),
        "before the older entries are taken"
    );
    assert_eq!(due(Some(2)), vec![ticket]);
    assert_eq!(due(None), vec![ticket], "where no entry waits");
    lane.go_silent(&ticket, now);
    assert!(
        due(Some(2)).is_empty(),
        "a binding passed over for a time is not due"
    );
}

/// KR-REQ-24.24: the baseline ends once, hands the outage back to be told, and moves the place from
/// which requests are offered again.
#[test]
fn kr_req_24_24_a_baseline_ends_once_and_hands_the_outage_back() {
    let lane = ObservationLane::new();
    let binding = binding_of(26);
    lane.began_connection();
    lane.set_ready(binding, lane.connection(), registration(1));
    lane.all_not_ready();
    lane.began_connection();
    let ticket = lane.set_ready_for_rebuild(binding, lane.connection(), registration(2), 2, 0);
    let outage = lane
        .finish_rebuild(&ticket, ticket.number(), 17)
        .expect("a baseline was owed");
    assert_eq!(outage.decode_queued, 2);
    let view = lane.view(binding).expect("the view stays");
    assert!(!view.rebuild_owed);
    assert_eq!(view.recorded_from, 17);
    assert_eq!(view.outage, Outage::default());
    assert_eq!(lane.finish_rebuild(&ticket, ticket.number(), 99), None);
    assert!(
        lane.rebuilds_due(None, tokio::time::Instant::now())
            .is_empty()
    );
}

/// KR-REQ-24.24: a baseline is owed to the registration it began on. A binding registered again on a
/// later connection, or not ready, is owed a baseline of its own, and the end of an earlier one
/// leaves it owed.
#[test]
fn kr_req_24_24_a_baseline_ends_only_for_the_registration_it_began_on() {
    let lane = ObservationLane::new();
    let binding = binding_of(27);
    lane.began_connection();
    lane.set_ready(binding, lane.connection(), registration(1));
    lane.all_not_ready();
    lane.began_connection();
    let first = lane.set_ready_for_rebuild(binding, lane.connection(), registration(2), 0, 0);
    assert!(lane.rebuild_owed_on(&first));

    // The runtime is lost and the component registered again on the next connection.
    lane.all_not_ready();
    assert!(
        !lane.rebuild_owed_on(&first) && lane.finish_rebuild(&first, first.number(), 5).is_none(),
        "a component that is gone is owed nothing, and the end of its baseline changes nothing"
    );
    lane.began_connection();
    let second = lane.set_ready_for_rebuild(binding, lane.connection(), registration(3), 0, 0);
    assert!(
        !lane.rebuild_owed_on(&first),
        "the first registration's baseline is not the second's"
    );
    assert_eq!(
        lane.finish_rebuild(&first, first.number(), 5),
        None,
        "the end of the first baseline leaves the second owed"
    );
    assert!(lane.rebuild_owed_on(&second));
    assert!(lane.finish_rebuild(&second, second.number(), 6).is_some());
    assert!(!lane.rebuild_owed_on(&second));
}

/// KR-REQ-24.24: a binding that is registered again on the same connection is owed a baseline of its
/// own, and the end of the baseline that was given to the registration before it does not end it.
#[test]
fn kr_req_24_24_a_baseline_given_to_an_older_registration_does_not_end_a_newer_ones() {
    let lane = ObservationLane::new();
    let binding = binding_of(28);
    lane.began_connection();
    lane.set_ready(binding, lane.connection(), registration(1));
    lane.all_not_ready();
    lane.began_connection();
    let connection = lane.connection();
    let first = lane.set_ready_for_rebuild(binding, connection, registration(2), 0, 0);
    // A reset: the binding is registered again, on the same connection.
    let second = lane.set_ready_for_rebuild(binding, connection, registration(3), 0, 0);

    assert_eq!(
        lane.finish_rebuild(&first, first.number(), 5),
        None,
        "the baseline given to the first registration ended the second one's"
    );
    let view = lane.view(binding).expect("the view stays");
    assert!(
        view.rebuild_owed,
        "the second registration is still owed its baseline"
    );
    assert_eq!(view.recorded_from, 0, "the place of the second baseline");

    // A baseline whose last call was made under another number than the ticket's ends nothing.
    assert_eq!(
        lane.finish_rebuild(&second, registration(99), 5),
        None,
        "a baseline whose last call was under another number ended the registration's"
    );
    assert!(lane.view(binding).expect("a view").rebuild_owed);
    assert!(
        lane.finish_rebuild(&second, second.number(), 5).is_some(),
        "the baseline given to the registration that stands ends it"
    );
}

// -- the window ------------------------------------------------------------------------------

const MEBIBYTE: usize = 1024 * 1024;

/// A fresh handle for each piece the cases record.
fn fresh() -> Option<SourceEventHandle> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    SourceEventHandle::new(format!("src-{}", NEXT.fetch_add(1, Ordering::Relaxed))).ok()
}

/// A lane of a session that can replay: the link speaks the fourth protocol, the host's writer is
/// open, and both sources are taken.
fn replaying_lane() -> ObservationLane {
    let lane = ObservationLane::new();
    lane.set_wanted(true, true);
    lane.set_writer_open_for_tests(Some(true));
    lane.session_changed(true);
    assert!(lane.is_capturing());
    lane
}

/// Takes the next entry off the lane and records it in the window of each of `bindings`, as the
/// pump does before it asks whether a binding is ready.
fn record(lane: &ObservationLane, bindings: &[BrokerBindingId]) -> Entry {
    let taken = lane.take();
    assert!(
        taken.loss.is_none(),
        "the case loses nothing: {:?}",
        taken.loss
    );
    let entry = taken.entry.expect("an entry waits");
    for binding in bindings {
        assert!(lane.capture(*binding, &entry, fresh).is_some());
    }
    lane.finish(&entry);
    entry
}

fn offer_news(lane: &ObservationLane, bindings: &[BrokerBindingId], bytes: usize) -> Entry {
    lane.push_native(news(bytes), 1);
    record(lane, bindings)
}

fn offer_request(lane: &ObservationLane, bindings: &[BrokerBindingId], bytes: usize) -> Entry {
    lane.push_native(request(bytes), 1);
    record(lane, bindings)
}

fn offer_span(lane: &ObservationLane, bindings: &[BrokerBindingId], bytes: usize) -> Entry {
    lane.push_terminal(&span(bytes), 1);
    record(lane, bindings)
}

/// The sequence numbers of the entries a binding's window holds, oldest first.
fn kept_seqs(lane: &ObservationLane, binding: BrokerBindingId) -> Vec<u64> {
    lane.window_of(binding)
        .map(|window| window.kept.iter().map(|(seq, ..)| *seq).collect())
        .unwrap_or_default()
}

/// The holes a binding's window has.
fn holes_of(lane: &ObservationLane, binding: BrokerBindingId) -> Vec<Hole> {
    lane.window_of(binding)
        .map(|window| window.holes)
        .unwrap_or_default()
}

/// Takes every entry the lane still holds.
fn drain(lane: &ObservationLane) {
    while let Some(entry) = lane.take().entry {
        lane.finish(&entry);
    }
}

/// A hole of one entry of `stream`.
fn hole_of_one(stream: Stream, seq: u64, bytes: usize) -> Hole {
    Hole {
        stream,
        first_seq: seq,
        last_seq: seq,
        events: 1,
        bytes: bytes as u64,
        merged: false,
    }
}

/// KR-REQ-24.24: what the lane lost carries the interval of the sequence numbers it counts, a merge
/// of two losses widens it and adds the counts, and the window records the loss as a hole bounded by
/// that interval. Seq 1 is refused for its size and comes with seq 2 as it is held; seq 3 then pushes
/// seq 0 and seq 2 out, and the loss that reaches it is the three merged.
#[test]
fn kr_req_24_24_a_loss_carries_the_interval_of_the_entries_it_counts_and_a_merge_widens_it() {
    let lane = replaying_lane();
    let binding = binding_of(31);
    lane.push_terminal(&span(MEBIBYTE), 1);
    lane.push_terminal(&span(5 * MEBIBYTE), 2);
    lane.push_terminal(&span(MEBIBYTE), 3);
    lane.push_terminal(&span(3 * MEBIBYTE), 4);
    let taken = lane.take();
    let loss = taken.loss.expect("the loss comes with the entry");
    let entry = taken.entry.expect("the newest entry fits");
    assert_eq!(entry.seq(), 3);
    assert_eq!(loss.terminal.events, 3);
    assert_eq!(
        (loss.terminal.first_seq, loss.terminal.last_seq),
        (Some(0), Some(2)),
        "the interval spans the entry pushed out first and the one pushed out last: {:?}",
        loss.terminal
    );

    lane.lose_to_window(binding, Stream::Terminal, loss.terminal);
    assert_eq!(
        holes_of(&lane, binding),
        vec![Hole {
            stream: Stream::Terminal,
            first_seq: 0,
            last_seq: 2,
            events: 3,
            bytes: 7 * MEBIBYTE as u64,
            merged: false,
        }],
        "the hole counts the payload and not the lane's overhead, and bounds the interval"
    );
    lane.finish(&entry);
}

/// KR-REQ-24.24: a binding keeps 64 holes. The one that makes 65 merges the two oldest of one
/// source, and holes of two sources are never merged, so each is judged against its own source.
#[test]
fn kr_req_24_24_the_sixty_fifth_hole_merges_the_two_oldest_of_one_source() {
    let lane = replaying_lane();
    let lost = |seq: u64| Tally {
        events: 1,
        bytes: 100 + 128,
        first_seq: Some(seq),
        last_seq: Some(seq),
    };

    // The oldest hole is a terminal one and there are two of them: those are merged.
    let alternating = binding_of(32);
    for seq in 0..64 {
        let stream = if seq % 2 == 0 {
            Stream::Terminal
        } else {
            Stream::Native
        };
        lane.lose_to_window(alternating, stream, lost(seq));
    }
    assert_eq!(holes_of(&lane, alternating).len(), 64);
    lane.lose_to_window(alternating, Stream::Terminal, lost(64));
    let holes = holes_of(&lane, alternating);
    assert_eq!(holes.len(), 64);
    assert_eq!(
        holes.first(),
        Some(&Hole {
            stream: Stream::Terminal,
            first_seq: 0,
            last_seq: 2,
            events: 2,
            bytes: 200,
            merged: true,
        }),
        "the two oldest terminal holes are one, bounded by both"
    );
    assert_eq!(
        holes.get(1),
        Some(&hole_of_one(Stream::Native, 1, 100)),
        "a native hole between the two is left as it was"
    );

    // The only terminal hole is the oldest: the two oldest native holes are merged, and it is not.
    let lopsided = binding_of(33);
    lane.lose_to_window(lopsided, Stream::Terminal, lost(0));
    for seq in 1..=64 {
        lane.lose_to_window(lopsided, Stream::Native, lost(seq));
    }
    let holes = holes_of(&lane, lopsided);
    assert_eq!(holes.len(), 64);
    assert_eq!(holes.first(), Some(&hole_of_one(Stream::Terminal, 0, 100)));
    assert_eq!(
        holes.get(1),
        Some(&Hole {
            stream: Stream::Native,
            first_seq: 1,
            last_seq: 2,
            events: 2,
            bytes: 200,
            merged: true,
        })
    );
}

/// KR-REQ-24.24: what `take` hands over for a binding is a hole in its window whether or not the
/// binding is ready, with the interval the loss bounds, for each source; and a lane that does not
/// record, on a session that cannot replay, makes none.
#[test]
fn kr_req_24_24_a_loss_for_a_binding_that_is_not_ready_becomes_a_hole_with_its_interval() {
    let lane = replaying_lane();
    // A binding the lane never saw ready: it has no view, and the window is still owed the hole.
    let binding = binding_of(34);
    assert!(lane.view(binding).is_none());

    for _ in 0..5 {
        lane.push_terminal(&span(MEBIBYTE), 1);
    }
    let first = lane.take();
    let loss = first.loss.expect("the two oldest were lost for room");
    let entry = first.entry.expect("the rest waits");
    lane.finish(&entry);
    drain(&lane);
    lane.lose_to_window(binding, Stream::Terminal, loss.terminal);

    for _ in 0..5 {
        lane.push_native(news(MEBIBYTE), 2);
    }
    let second = lane.take();
    let loss = second
        .loss
        .expect("the two oldest frames were lost for room");
    let entry = second.entry.expect("the rest waits");
    lane.finish(&entry);
    drain(&lane);
    let native = loss
        .native
        .first()
        .expect("the loss names the frames' source");
    lane.lose_to_window(binding, Stream::Native, native.tally);

    assert_eq!(
        holes_of(&lane, binding),
        vec![
            Hole {
                stream: Stream::Terminal,
                first_seq: 0,
                last_seq: 1,
                events: 2,
                bytes: 2 * MEBIBYTE as u64,
                merged: false,
            },
            Hole {
                stream: Stream::Native,
                first_seq: 5,
                last_seq: 6,
                events: 2,
                bytes: 2 * MEBIBYTE as u64,
                merged: false,
            },
        ]
    );

    // A session that cannot replay records nothing, and a window it had is gone.
    lane.session_changed(false);
    lane.lose_to_window(binding, Stream::Terminal, loss.terminal);
    lane.lose_to_window(binding, Stream::Native, native.tally);
    assert!(lane.window_of(binding).is_none());
}

/// KR-REQ-24.24: a flood of terminal output evicts terminal output and no upstream frame, because
/// each source keeps its own budget.
#[test]
fn kr_req_24_24_a_terminal_flood_evicts_no_upstream_frame() {
    let lane = replaying_lane();
    let binding = binding_of(35);
    let frames: Vec<u64> = (0..3)
        .map(|_| offer_news(&lane, &[binding], 100 * 1024).seq())
        .collect();
    // Twelve mebibytes of terminal output into a window that keeps four.
    for _ in 0..6 {
        offer_span(&lane, &[binding], 2 * MEBIBYTE);
    }
    let window = lane.window_of(binding).expect("the binding has a window");
    let native: Vec<u64> = window
        .kept
        .iter()
        .filter(|(_, stream, _)| *stream == Stream::Native)
        .map(|(seq, ..)| *seq)
        .collect();
    let terminal_kept = window.kept.len() - native.len();
    assert_eq!(native, frames, "every upstream frame is still held");
    assert!(
        window
            .holes
            .iter()
            .all(|hole| hole.stream == Stream::Terminal)
    );
    let evicted: u64 = window.holes.iter().map(|hole| hole.events).sum();
    assert!(terminal_kept >= 1, "the newest terminal output is held");
    assert_eq!(
        terminal_kept as u64 + evicted,
        6,
        "what terminal output the window does not hold is a hole, and nothing is missing"
    );
}

/// KR-REQ-24.24: when the windows of all bindings are over their budget together, terminal output
/// goes first, the oldest across bindings; then upstream frames, the oldest; and a request the
/// upstream waits on goes last, even where it is the oldest of all.
#[test]
fn kr_req_24_24_the_windows_give_way_terminal_output_first_then_frames_and_a_request_last() {
    let (a, b, c) = (binding_of(36), binding_of(37), binding_of(38));

    // Terminal output first, and the oldest of it, whichever binding holds it.
    let lane = replaying_lane();
    let frame = offer_news(&lane, &[a], MEBIBYTE).seq();
    let oldest = offer_span(&lane, &[a], 3 * MEBIBYTE).seq();
    let second = offer_span(&lane, &[b], 3 * MEBIBYTE + MEBIBYTE / 2).seq();
    assert_eq!(
        kept_seqs(&lane, a),
        vec![frame, oldest],
        "the windows fit so far"
    );
    let newest = offer_span(&lane, &[c], 3 * MEBIBYTE).seq();
    assert_eq!(
        kept_seqs(&lane, a),
        vec![frame],
        "the oldest terminal output went"
    );
    assert_eq!(
        holes_of(&lane, a),
        vec![hole_of_one(Stream::Terminal, oldest, 3 * MEBIBYTE)]
    );
    assert_eq!(kept_seqs(&lane, b), vec![second]);
    assert_eq!(kept_seqs(&lane, c), vec![newest]);
    let (windows, batches) = lane.window_bytes();
    assert!(windows + batches <= WINDOWS_BYTES);

    // Then frames, and a request last though it is the oldest.
    let lane = replaying_lane();
    let waiting = offer_request(&lane, &[a], 3 * MEBIBYTE).seq();
    let older = offer_news(&lane, &[b], 3 * MEBIBYTE).seq();
    let newer = offer_news(&lane, &[c], 3 * MEBIBYTE).seq();
    assert_eq!(kept_seqs(&lane, a), vec![waiting], "the request is kept");
    assert!(kept_seqs(&lane, b).is_empty());
    assert_eq!(
        holes_of(&lane, b),
        vec![hole_of_one(Stream::Native, older, 3 * MEBIBYTE)]
    );
    assert_eq!(kept_seqs(&lane, c), vec![newer]);

    // A request is evicted only where nothing else is left to give.
    let lane = replaying_lane();
    let first = offer_request(&lane, &[a], 3 * MEBIBYTE).seq();
    let second = offer_request(&lane, &[b], 3 * MEBIBYTE).seq();
    let third = offer_request(&lane, &[c], 3 * MEBIBYTE).seq();
    assert!(kept_seqs(&lane, a).is_empty());
    assert_eq!(
        holes_of(&lane, a),
        vec![hole_of_one(Stream::Native, first, 3 * MEBIBYTE)]
    );
    assert_eq!(kept_seqs(&lane, b), vec![second]);
    assert_eq!(kept_seqs(&lane, c), vec![third]);
}

/// KR-REQ-24.24: an entry larger than its source's budget is never kept: it is a hole at once, and
/// what follows it is kept as usual. Each is just under what the lane itself holds.
#[test]
fn kr_req_24_24_an_entry_larger_than_its_sources_budget_is_a_hole() {
    let lane = replaying_lane();
    let binding = binding_of(39);
    let big = 4 * MEBIBYTE - 500;
    let early_frame = offer_news(&lane, &[binding], 1000).seq();
    let early_output = offer_span(&lane, &[binding], 1000).seq();
    let frame = offer_news(&lane, &[binding], big).seq();
    let output = offer_span(&lane, &[binding], big).seq();
    assert_eq!(
        kept_seqs(&lane, binding),
        vec![early_frame, early_output],
        "an entry that is too large is refused alone: it evicts nothing that was kept"
    );
    assert_eq!(
        holes_of(&lane, binding),
        vec![
            hole_of_one(Stream::Native, frame, big),
            hole_of_one(Stream::Terminal, output, big),
        ]
    );
    let small = offer_span(&lane, &[binding], 1000).seq();
    assert_eq!(
        kept_seqs(&lane, binding),
        vec![early_frame, early_output, small]
    );
}

/// KR-REQ-24.24: each piece of an entry has a handle for good: a request keeps the handle the broker
/// retained it under, any other frame is given one, and a span of terminal output is given one for
/// each piece the host takes, a quarter of a mebibyte of it.
#[test]
fn kr_req_24_24_each_piece_of_an_entry_is_recorded_under_a_handle_of_its_own() {
    let lane = replaying_lane();
    let binding = binding_of(40);
    let retained = fresh().expect("a handle");
    lane.push_native(
        NativeFrame {
            handle: Some(retained.clone()),
            ..request(1000)
        },
        1,
    );
    let taken = lane.take().entry.expect("the request waits");
    let handles = lane.capture(binding, &taken, fresh).expect("recorded");
    lane.finish(&taken);
    assert_eq!(handles, vec![retained]);

    lane.push_terminal(&span(600 * 1024), 2);
    let taken = lane.take().entry.expect("the output waits");
    let handles = lane.capture(binding, &taken, fresh).expect("recorded");
    lane.finish(&taken);
    assert_eq!(handles.len(), 3, "600 KiB is three pieces");
    let mut distinct = handles.clone();
    distinct.sort_by(|left, right| left.as_str().cmp(right.as_str()));
    distinct.dedup();
    assert_eq!(distinct.len(), 3);
    let window = lane.window_of(binding).expect("a window");
    assert_eq!(window.kept.last().map(|(_, _, held)| held), Some(&handles));
}

/// KR-REQ-24.24: the lane records only on a session that can replay, a connection over the fourth
/// plugin host protocol to a host whose writer is open: with the writer closed, or on the third
/// protocol, nothing is recorded and no window is held.
#[test]
fn kr_req_24_24_a_session_that_cannot_replay_records_nothing_and_holds_no_window() {
    let lane = ObservationLane::new();
    lane.set_wanted(true, true);
    let binding = binding_of(41);

    // As shipped: the lane follows the host's gate, which the part leaves closed.
    lane.session_changed(true);
    assert_eq!(
        lane.is_capturing(),
        kr_protocol::retained::replay_writer_open()
    );

    // The writer closed: nothing is recorded on the fourth protocol.
    lane.set_writer_open_for_tests(Some(false));
    lane.session_changed(true);
    assert!(!lane.is_capturing());
    lane.push_terminal(&span(1000), 1);
    let entry = lane.take().entry.expect("the output waits");
    assert!(lane.capture(binding, &entry, fresh).is_none());
    lane.finish(&entry);
    assert!(lane.window_of(binding).is_none());

    // The writer open: recorded.
    lane.set_writer_open_for_tests(Some(true));
    lane.session_changed(true);
    lane.push_terminal(&span(1000), 2);
    let entry = lane.take().entry.expect("the output waits");
    assert!(lane.capture(binding, &entry, fresh).is_some());
    lane.finish(&entry);
    assert_eq!(kept_seqs(&lane, binding), vec![entry.seq()]);

    // A connection over the third protocol: the window is dropped, since nothing would read it.
    lane.session_changed(false);
    assert!(!lane.is_capturing());
    assert!(lane.window_of(binding).is_none());
    assert_eq!(lane.window_bytes(), (0, 0));
}

#[test]
fn queued_observations_leave_holes_after_a_privacy_cycle() {
    let lane = Arc::new(replaying_lane());
    let binding = binding_of(42);
    lane.push_terminal(&span(10), 1);
    lane.push_native(news(20), 2);
    let mut privacy = ObservationPrivacy::over(Arc::clone(&lane));
    let generation = PrivacyGeneration::new(1);
    privacy.fence(generation).expect("privacy starts");
    privacy
        .remove_retained(generation)
        .expect("windows cleared");
    lane.set_private(false);
    let output = record(&lane, &[binding]);
    let frame = record(&lane, &[binding]);
    assert!(
        kept_seqs(&lane, binding).is_empty(),
        "queued observations entered replay"
    );
    assert_eq!(
        holes_of(&lane, binding),
        [
            hole_of_one(Stream::Terminal, output.seq(), 10),
            hole_of_one(Stream::Native, frame.seq(), 20),
        ]
    );
    let fresh = offer_span(&lane, &[binding], 30);
    assert_eq!(kept_seqs(&lane, binding), [fresh.seq()]);
    assert_eq!(lane.in_flight(), 0);
}

/// KR-REQ-24.27: privacy mode empties every window and the subsystem says what it removed, the
/// entries and the bytes they were charged; an entry made in privacy mode is never kept, however
/// privacy mode stands when the pump takes it, and is a hole.
#[test]
fn kr_req_24_27_privacy_mode_empties_the_windows_and_a_private_entry_is_a_hole() {
    let lane = Arc::new(replaying_lane());
    let binding = binding_of(42);
    offer_news(&lane, &[binding], 100 * 1024);
    offer_request(&lane, &[binding], 50 * 1024);
    offer_span(&lane, &[binding], 200 * 1024);
    let held = lane.window_of(binding).expect("a window");
    assert_eq!(held.kept.len(), 3);

    let mut privacy = ObservationPrivacy::over(Arc::clone(&lane));
    let generation = PrivacyGeneration::new(1);
    privacy.fence(generation).expect("the fence runs");
    assert!(lane.is_private());
    let removed = privacy.remove_retained(generation).expect("removal runs");
    assert_eq!(removed.records, 3);
    assert_eq!(removed.bytes, held.charged - FIXED_BYTES);
    assert!(lane.window_of(binding).is_none());

    // Made in privacy mode and taken in it.
    lane.push_terminal(&span(1000), 1);
    let private = record(&lane, &[binding]);
    assert!(private.private);
    assert!(kept_seqs(&lane, binding).is_empty());
    assert_eq!(
        holes_of(&lane, binding),
        vec![hole_of_one(Stream::Terminal, private.seq(), 1000)]
    );

    // Made in privacy mode and taken after it ended: still a hole. Made after, kept.
    lane.push_terminal(&span(2000), 2);
    lane.set_private(false);
    let late = record(&lane, &[binding]);
    assert!(late.private);
    let after = offer_span(&lane, &[binding], 3000);
    assert!(!after.private);
    assert_eq!(kept_seqs(&lane, binding), vec![after.seq()]);
    assert_eq!(
        holes_of(&lane, binding).last(),
        Some(&hole_of_one(Stream::Terminal, late.seq(), 2000))
    );
}

/// KR-REQ-24.24: a batch the pump holds in flight is charged beside the windows against their
/// budget until it is dropped. The windows give way to it and evict their own references, and the
/// batch is never evicted: the total still counts it. Privacy mode is not complete while the pump
/// holds one, whatever the windows were emptied of.
#[test]
fn kr_req_24_24_a_batch_in_flight_is_charged_beside_the_windows_and_never_evicted() {
    let lane = Arc::new(replaying_lane());
    let (a, b) = (binding_of(43), binding_of(44));
    let first = offer_span(&lane, &[a], 3 * MEBIBYTE).seq();
    offer_span(&lane, &[b], 3 * MEBIBYTE);
    let (windows, batches) = lane.window_bytes();
    assert_eq!(batches, 0);
    assert!(windows <= WINDOWS_BYTES);

    let batch = lane.begin_batch(5 * MEBIBYTE as u64);
    assert_eq!(batch.bytes(), 5 * MEBIBYTE as u64);
    let (windows, batches) = lane.window_bytes();
    assert_eq!(batches, 5 * MEBIBYTE as u64, "the batch is charged in full");
    assert!(
        windows + batches <= WINDOWS_BYTES,
        "the windows gave way: {windows} and {batches}"
    );
    assert!(
        kept_seqs(&lane, a).is_empty(),
        "the oldest entry went first"
    );
    assert_eq!(
        holes_of(&lane, a),
        vec![hole_of_one(Stream::Terminal, first, 3 * MEBIBYTE)]
    );

    // The privacy subsystem is not done while the batch is held, though no window holds anything.
    let mut privacy = ObservationPrivacy::over(Arc::clone(&lane));
    assert_eq!(privacy.outstanding(), Ok(5 * MEBIBYTE as u64));
    privacy
        .remove_retained(PrivacyGeneration::new(1))
        .expect("removal runs");
    assert_eq!(lane.window_bytes(), (0, 5 * MEBIBYTE as u64));
    assert_eq!(privacy.outstanding(), Ok(5 * MEBIBYTE as u64));

    drop(batch);
    assert_eq!(privacy.outstanding(), Ok(0));
    assert_eq!(lane.batches_in_flight(), 0);
}

/// A state of `bytes` bytes, taken under the package and generation the cases restore into, with
/// what the component had consumed of each source.
fn held_at(
    native: Option<SourceEventHandle>,
    terminal: Option<SourceEventHandle>,
    bytes: usize,
) -> Held {
    Held {
        package_digest: Digest256::from_bytes([7; 32]),
        generation: 3,
        state: vec![1; bytes],
        cursor: Cursor {
            native,
            terminal,
            clean: true,
        },
    }
}

/// The handle the first piece of the entry `seq` went out under.
fn handle_of(lane: &ObservationLane, binding: BrokerBindingId, seq: u64) -> SourceEventHandle {
    lane.window_of(binding)
        .and_then(|window| {
            window
                .kept
                .into_iter()
                .find(|(held, ..)| *held == seq)
                .and_then(|(_, _, handles)| handles.into_iter().next())
        })
        .expect("the window holds the entry")
}

/// A lane of a session that can replay, with `binding` registered and ready, and the ticket of its
/// registration.
fn ready_lane_with_ticket(binding: BrokerBindingId) -> (ObservationLane, Ticket) {
    let lane = replaying_lane();
    let ticket = lane.set_ready(binding, lane.connection(), registration(1));
    (lane, ticket)
}

/// The ticket the link takes before it asks a component for its state: the registration is offered
/// something, and the lane begins the checkpoint under its number.
fn checkpoint_of(lane: &ObservationLane, ticket: &Ticket) -> CheckpointTicket {
    let now = tokio::time::Instant::now();
    lane.offered(ticket, now);
    lane.begin_checkpoint(ticket.binding(), ticket.number(), now)
        .expect("the registration is ready, was offered something, and privacy mode is off")
}

/// KR-REQ-24.24: two checkpoints with an unchanged upstream position and only terminal output between
/// them are no false gap. The first trims the frame it covers, and its anchor stays, so that the
/// second still finds the position it names.
#[test]
fn kr_req_24_24_a_second_checkpoint_at_the_same_position_finds_its_anchor() {
    let binding = binding_of(60);
    let (lane, ticket) = ready_lane_with_ticket(binding);
    let frame = offer_news(&lane, &[binding], 100);
    let first_span = offer_span(&lane, &[binding], 100);
    let at = handle_of(&lane, binding, frame.seq());
    let checkpoint = checkpoint_of(&lane, &ticket);

    assert!(lane.hold(&checkpoint, held_at(Some(at.clone()), None, 10)));
    assert_eq!(
        kept_seqs(&lane, binding),
        vec![first_span.seq()],
        "what the state covers is trimmed"
    );
    let view = lane.window_of(binding).expect("a window");
    assert_eq!(
        view.native_anchor.map(|anchor| anchor.handle),
        Some(at.clone()),
        "the trim sets the anchor"
    );

    let second_span = offer_span(&lane, &[binding], 100);
    assert!(
        lane.hold(&checkpoint, held_at(Some(at), None, 12)),
        "the position the frame had is still known after its payload went"
    );
    assert_eq!(
        kept_seqs(&lane, binding),
        vec![first_span.seq(), second_span.seq()]
    );
    assert!(holes_of(&lane, binding).is_empty(), "a trim is no hole");
    let restorable = lane
        .restore_of(binding, Digest256::from_bytes([7; 32]), 3)
        .expect("the window holds everything above the position");
    assert_eq!(
        restorable.state.len(),
        12,
        "the newer state is the held one"
    );
}

/// KR-REQ-24.24: a checkpoint that is not held trims nothing: privacy mode changed after it was
/// asked for, the component was handed something made in privacy mode, the cursor is not a prefix
/// or names an event the window never held. The state held before stays.
#[test]
fn kr_req_24_24_a_checkpoint_that_is_not_held_trims_nothing() {
    let binding = binding_of(61);
    let (lane, ticket) = ready_lane_with_ticket(binding);
    let frame = offer_news(&lane, &[binding], 100);
    let later = offer_news(&lane, &[binding], 100);
    let at = handle_of(&lane, binding, frame.seq());
    let early = checkpoint_of(&lane, &ticket);

    lane.set_private(true);
    lane.set_private(false);
    assert!(
        !lane.hold(&early, held_at(Some(at.clone()), None, 10)),
        "asked for before a change of privacy mode"
    );
    assert_eq!(kept_seqs(&lane, binding), vec![frame.seq(), later.seq()]);
    assert!(lane.window_of(binding).unwrap().native_anchor.is_none());

    let checkpoint = checkpoint_of(&lane, &ticket);
    let not_a_prefix = Held {
        cursor: Cursor {
            clean: false,
            ..held_at(Some(at.clone()), None, 10).cursor
        },
        ..held_at(None, None, 10)
    };
    assert!(!lane.hold(&checkpoint, not_a_prefix));
    let never_offered = SourceEventHandle::new("src-never").unwrap();
    assert!(!lane.hold(&checkpoint, held_at(Some(never_offered), None, 10)));
    assert_eq!(kept_seqs(&lane, binding), vec![frame.seq(), later.seq()]);

    assert!(lane.hold(&checkpoint, held_at(Some(at.clone()), None, 10)));
    assert_eq!(kept_seqs(&lane, binding), vec![later.seq()]);

    // Handed something made in privacy mode: no state is taken from it until it starts again, and
    // the state held before stays with what it needs.
    let third = offer_news(&lane, &[binding], 100);
    lane.expose(binding, true);
    let newer = handle_of(&lane, binding, later.seq());
    assert!(!lane.hold(&checkpoint, held_at(Some(newer), None, 20)));
    assert_eq!(kept_seqs(&lane, binding), vec![later.seq(), third.seq()]);
    assert_eq!(
        lane.restore_of(binding, Digest256::from_bytes([7; 32]), 3)
            .expect("the first state stays")
            .state
            .len(),
        10
    );
}

/// KR-REQ-24.24: what the window evicts above what a state covers is a hole, and the state can no
/// longer be completed: it is dropped with its anchors. What is trimmed at or below is no hole. A
/// state taken under another package or generation is dropped too.
#[test]
fn kr_req_24_24_an_eviction_above_the_position_ends_the_state_and_a_trim_does_not() {
    let binding = binding_of(62);
    let (lane, ticket) = ready_lane_with_ticket(binding);
    let frame = offer_news(&lane, &[binding], 100);
    let at = handle_of(&lane, binding, frame.seq());
    let checkpoint = checkpoint_of(&lane, &ticket);
    assert!(lane.hold(&checkpoint, held_at(Some(at), None, 10)));
    assert!(holes_of(&lane, binding).is_empty(), "a trim is no hole");

    offer_span(&lane, &[binding], MEBIBYTE);
    offer_span(&lane, &[binding], MEBIBYTE);
    assert!(
        lane.restore_of(binding, Digest256::from_bytes([7; 32]), 3)
            .is_ok(),
        "everything above the position is still held"
    );
    offer_span(&lane, &[binding], MEBIBYTE);
    offer_span(&lane, &[binding], MEBIBYTE);
    assert_eq!(holes_of(&lane, binding).len(), 1, "the oldest span went");
    assert_eq!(
        lane.restore_of(binding, Digest256::from_bytes([7; 32]), 3),
        Err(NoRestore::Hole)
    );
    assert_eq!(lane.states_held(), (0, 0));
    assert!(lane.window_of(binding).unwrap().native_anchor.is_none());

    // Another generation of the source: the state is not this component's to restore.
    let again = offer_news(&lane, &[binding], 100);
    let at = handle_of(&lane, binding, again.seq());
    assert!(lane.hold(&checkpoint, held_at(Some(at), None, 10)));
    assert_eq!(
        lane.restore_of(binding, Digest256::from_bytes([7; 32]), 4),
        Err(NoRestore::Changed)
    );
    assert_eq!(lane.states_held(), (0, 0));
}

/// KR-REQ-24.24: a state held for one binding that no longer fits when another binding's is held
/// is dropped, oldest first, and its anchors with it: its next recovery starts from the baseline,
/// and its next checkpoint starts a line of its own that can be restored.
#[test]
fn kr_req_24_24_a_state_dropped_for_room_takes_its_anchors_with_it() {
    let (a, b) = (binding_of(63), binding_of(64));
    let lane = replaying_lane();
    let ticket_a = lane.set_ready(a, lane.connection(), registration(1));
    let ticket_b = lane.set_ready(b, lane.connection(), registration(2));
    let first = offer_news(&lane, &[a, b], 100);
    let checkpoint_a = checkpoint_of(&lane, &ticket_a);
    let checkpoint_b = checkpoint_of(&lane, &ticket_b);
    let five = 5 * MEBIBYTE;
    assert!(lane.hold(
        &checkpoint_a,
        held_at(Some(handle_of(&lane, a, first.seq())), None, five)
    ));
    assert!(lane.window_of(a).unwrap().native_anchor.is_some());
    assert!(lane.hold(
        &checkpoint_b,
        held_at(Some(handle_of(&lane, b, first.seq())), None, five)
    ));

    assert_eq!(
        lane.restore_of(a, Digest256::from_bytes([7; 32]), 3),
        Err(NoRestore::NoState)
    );
    assert!(lane.window_of(a).unwrap().native_anchor.is_none());
    assert_eq!(lane.states_held(), (1, five as u64));
    assert!(
        lane.restore_of(b, Digest256::from_bytes([7; 32]), 3)
            .is_ok(),
        "the binding whose state fits keeps it"
    );

    // The old position no longer maps for the first binding; a later one does.
    assert!(!lane.hold(
        &checkpoint_a,
        held_at(Some(SourceEventHandle::new("src-old").unwrap()), None, 10)
    ));
    let next = offer_news(&lane, &[a], 100);
    assert!(lane.hold(
        &checkpoint_a,
        held_at(Some(handle_of(&lane, a, next.seq())), None, 10)
    ));
    assert!(
        lane.restore_of(a, Digest256::from_bytes([7; 32]), 3)
            .is_ok()
    );
}

/// The sequence number, source and piece of each piece a replay step sends.
fn sent(step: &kr_worker::broker::window::ReplayStep) -> Vec<(u64, Stream, usize)> {
    step.pieces
        .iter()
        .map(|piece| (piece.entry.seq(), piece.stream, piece.piece))
        .collect()
}

/// KR-REQ-24.24: a span the state's through is inside of continues from the piece after it, once
/// each, and never sends the piece the state covers again. The span stays in the window, since the
/// rest of it is still owed; what lies after it is sent in its turn.
#[test]
fn kr_req_24_24_a_replay_continues_a_span_after_the_piece_the_state_covers() {
    let binding = binding_of(65);
    let (lane, ticket) = ready_lane_with_ticket(binding);
    // Two pieces: a full one and a short one.
    let long = offer_span(&lane, &[binding], 256 * 1024 + 4096);
    let handles = lane
        .window_of(binding)
        .and_then(|window| window.kept.into_iter().next())
        .map(|(_, _, handles)| handles)
        .expect("the span is held");
    assert_eq!(handles.len(), 2);
    let checkpoint = checkpoint_of(&lane, &ticket);
    assert!(lane.hold(&checkpoint, held_at(None, Some(handles[0].clone()), 10)));
    assert_eq!(
        kept_seqs(&lane, binding),
        vec![long.seq()],
        "the rest of the span is still owed"
    );

    let mut progress = lane.replay_start(binding);
    assert_eq!(
        progress.terminal,
        Some(Place {
            seq: long.seq(),
            piece: 0
        })
    );
    let after = offer_news(&lane, &[binding], 100);
    let step = lane
        .replay_step(binding, &mut progress, u64::MAX)
        .expect("the window holds everything above the state");
    assert_eq!(
        sent(&step),
        vec![
            (long.seq(), Stream::Terminal, 1),
            (after.seq(), Stream::Native, 0)
        ],
        "the first piece is not sent again, the second once"
    );
    assert_eq!(step.pieces[0].handle, handles[1]);
    assert!(step.complete);
    let again = lane
        .replay_step(binding, &mut progress, u64::MAX)
        .expect("nothing was lost");
    assert!(
        again.pieces.is_empty() && again.complete,
        "nothing is sent twice"
    );
}

/// KR-REQ-24.24: a replay sends the entries above what the state covers of each source, in the order
/// the lane produced them whichever source they came from, a few at a time, and each once.
#[test]
fn kr_req_24_24_a_replay_sends_both_sources_in_order_a_step_at_a_time() {
    let binding = binding_of(66);
    let (lane, ticket) = ready_lane_with_ticket(binding);
    let first = offer_news(&lane, &[binding], 100);
    let terminal = offer_span(&lane, &[binding], 100);
    let second = offer_news(&lane, &[binding], 100);
    let last = offer_span(&lane, &[binding], 100);
    let checkpoint = checkpoint_of(&lane, &ticket);
    let covered = handle_of(&lane, binding, first.seq());
    assert!(lane.hold(&checkpoint, held_at(Some(covered), None, 10)));

    let mut progress = lane.replay_start(binding);
    let mut order = Vec::new();
    let mut steps = 0;
    loop {
        let step = lane
            .replay_step(binding, &mut progress, 1)
            .expect("nothing was lost");
        steps += 1;
        assert!(step.pieces.len() <= 1, "a step of one byte sends one piece");
        order.extend(sent(&step));
        if step.complete {
            break;
        }
        assert!(steps < 10, "the replay makes progress");
    }
    assert_eq!(
        order,
        vec![
            (terminal.seq(), Stream::Terminal, 0),
            (second.seq(), Stream::Native, 0),
            (last.seq(), Stream::Terminal, 0)
        ],
        "the frame the state covers is not sent, and the rest in the order produced"
    );
}

/// KR-REQ-24.24: a replay ends where the window lost an entry above what the state covers, after it
/// began as well as before: what the component was offered is then no prefix the window can vouch
/// for, and the binding takes the fresh-instance path.
#[test]
fn kr_req_24_24_a_replay_ends_where_the_window_lost_something_above_the_state() {
    let binding = binding_of(67);
    let (lane, ticket) = ready_lane_with_ticket(binding);
    let frame = offer_news(&lane, &[binding], 100);
    let checkpoint = checkpoint_of(&lane, &ticket);
    let covered = handle_of(&lane, binding, frame.seq());
    assert!(lane.hold(&checkpoint, held_at(Some(covered), None, 10)));
    offer_span(&lane, &[binding], MEBIBYTE);
    let mut progress = lane.replay_start(binding);
    let step = lane
        .replay_step(binding, &mut progress, 256 * 1024)
        .expect("nothing was lost yet");
    assert_eq!(
        step.pieces.len(),
        1,
        "a step of one piece's size sends one piece"
    );
    assert!(!step.complete);

    // Events arrive faster than the replay sends them: the window gives up its oldest span.
    for _ in 0..4 {
        offer_span(&lane, &[binding], MEBIBYTE);
    }
    assert_eq!(
        lane.replay_step(binding, &mut progress, u64::MAX).err(),
        Some(Broken)
    );
}

/// KR-REQ-24.24: a binding that was offered events is due its state when it has been quiet, or when
/// the last attempt is old, and never while privacy mode stands, after its component was handed
/// something made in it, or while a replay is owed.
#[test]
fn kr_req_24_24_a_binding_is_due_its_state_when_quiet_and_never_under_privacy_or_marked_or_owed_a_replay()
 {
    let binding = binding_of(70);
    let (lane, ticket) = ready_lane_with_ticket(binding);
    let start = tokio::time::Instant::now();
    assert!(lane.checkpoint_due(start).is_empty(), "nothing was offered");
    lane.offered(&ticket, start);
    assert_eq!(
        lane.checkpoint_due(start),
        vec![binding],
        "a binding never asked is due as soon as it was offered something"
    );
    assert!(
        lane.begin_checkpoint(binding, registration(1), start)
            .is_some(),
        "the state is asked for"
    );
    assert!(
        lane.checkpoint_due(start).is_empty(),
        "asked, and nothing since"
    );
    assert_eq!(lane.next_checkpoint(start), None);

    // Offered after the attempt: due when quiet, or when the attempt is old.
    let busy = start + Duration::from_secs(10);
    lane.offered(&ticket, busy);
    assert!(
        lane.checkpoint_due(busy).is_empty(),
        "not quiet, and the attempt is young"
    );
    assert_eq!(lane.next_checkpoint(busy), Some(QUIET_BEFORE_CHECKPOINT));
    let quiet = busy + QUIET_BEFORE_CHECKPOINT;
    assert_eq!(lane.checkpoint_due(quiet), vec![binding]);
    lane.offered(&ticket, start + Duration::from_secs(59));
    assert!(
        lane.checkpoint_due(start + Duration::from_secs(59))
            .is_empty()
    );
    assert_eq!(
        lane.checkpoint_due(start + CHECKPOINT_EVERY),
        vec![binding],
        "an attempt a minute old, though the binding is never quiet"
    );

    lane.set_private(true);
    assert!(lane.checkpoint_due(quiet + CHECKPOINT_EVERY).is_empty());
    assert_eq!(lane.next_checkpoint(quiet), None);
    lane.set_private(false);
    assert_eq!(lane.checkpoint_due(quiet + CHECKPOINT_EVERY), vec![binding]);
    lane.set_ready_for_replay(binding, lane.connection(), registration(2), 0, 0);
    assert!(
        lane.checkpoint_due(quiet + CHECKPOINT_EVERY).is_empty(),
        "a state is not taken in the middle of a replay"
    );
    lane.abandon_replay(binding, NotRestored::Interrupted);
    let third = lane.set_ready(binding, lane.connection(), registration(3));
    lane.offered(&third, start);
    lane.expose(binding, true);
    assert!(
        lane.checkpoint_due(quiet + CHECKPOINT_EVERY).is_empty(),
        "no state is taken from a component handed something made in privacy mode"
    );
}

/// A lane whose `binding` held a state at its first frame and whose component was restored from it
/// after the runtime was lost: the entries above the state wait in the window to be replayed.
/// Returns the handles the state covers of each source, and the entries above.
fn restored(binding: BrokerBindingId) -> (ObservationLane, [SourceEventHandle; 2], [Entry; 2]) {
    let (lane, ticket) = ready_lane_with_ticket(binding);
    let news = offer_news(&lane, &[binding], 100);
    let output = offer_span(&lane, &[binding], 100);
    let covered = [
        handle_of(&lane, binding, news.seq()),
        handle_of(&lane, binding, output.seq()),
    ];
    let state = held_at(Some(covered[0].clone()), Some(covered[1].clone()), 10);
    assert!(lane.hold(&checkpoint_of(&lane, &ticket), state));
    let above = [
        offer_news(&lane, &[binding], 100),
        offer_span(&lane, &[binding], 100),
    ];
    lane.all_not_ready();
    lane.set_ready_for_replay(binding, lane.connection(), registration(2), 2, 1);
    (lane, covered, above)
}

/// The ticket of the replay `binding` is owed now.
fn replaying_ticket(lane: &ObservationLane, binding: BrokerBindingId) -> Ticket {
    lane.replaying()
        .into_iter()
        .find(|ticket| ticket.binding() == binding)
        .expect("the binding is owed a replay")
}

/// Sends what the window holds above the state, as the pump does, and says so to the lane.
fn send_all(lane: &ObservationLane, binding: BrokerBindingId, sent: Sent) {
    let ticket = replaying_ticket(lane, binding);
    let mut progress = lane.replay_start(binding);
    let step = lane
        .replay_step(binding, &mut progress, u64::MAX)
        .expect("the window holds everything above the state");
    assert!(step.complete);
    let free = lane.replay_of(binding).expect("a replay").free;
    lane.replay_stepped(
        &ticket,
        Stepped {
            number: ticket.number(),
            progress,
            last: progress,
            sent,
            free,
            complete: true,
        },
    );
}

/// KR-REQ-24.24: a step that was made for a registration whose replay has since been replaced does
/// not move the replay that replaced it.
#[test]
fn kr_req_24_24_a_stale_update_does_not_move_a_newer_replay() {
    let binding = binding_of(73);
    let (lane, ..) = restored(binding);
    let older = replaying_ticket(&lane, binding);
    // The runtime is lost again and the component restored once more, under a new registration.
    lane.all_not_ready();
    lane.set_ready_for_replay(binding, lane.connection(), registration(3), 2, 1);
    let start = lane.replay_start(binding);
    let mut far = start;
    lane.replay_step(binding, &mut far, u64::MAX)
        .expect("the window holds everything above the state");
    assert_ne!(far, start, "the step moves");

    // The step that the first registration's replay made is written back late.
    let newer = lane.replay_of(binding).expect("the newer replay stands");
    lane.replay_stepped(
        &older,
        Stepped {
            number: older.number(),
            progress: far,
            last: newer.last,
            sent: newer.sent,
            free: newer.free,
            complete: false,
        },
    );

    let replay = lane.replay_of(binding).expect("the newer replay stands");
    assert_eq!(
        replay.progress, start,
        "the newer replay's progress is its start"
    );
}

/// KR-REQ-24.24 (a restored component's losses): a component restored from its state owes no
/// snapshot for what it failed to be handed before the loss, since the replay sends what it was
/// not handed, and the binding is offered nothing live until the replay is proved.
#[test]
fn kr_req_24_24_a_restored_component_owes_no_snapshot_and_is_offered_nothing_live() {
    let binding = binding_of(71);
    let (lane, ticket) = ready_lane_with_ticket(binding);
    let news = offer_news(&lane, &[binding], 100);
    let covered = handle_of(&lane, binding, news.seq());
    assert!(lane.hold(
        &checkpoint_of(&lane, &ticket),
        held_at(Some(covered), None, 10)
    ));
    offer_news(&lane, &[binding], 100);
    // A hand-over failed while the runtime stopped answering: a loss, and a snapshot owed.
    assert!(
        lane.lose(&ticket, "the runtime did not answer".to_owned())
            .is_some()
    );
    assert!(lane.view(binding).unwrap().owes().is_some());

    lane.all_not_ready();
    lane.set_ready_for_replay(binding, lane.connection(), registration(2), 3, 0);
    let view = lane.view(binding).expect("a view");
    assert!(view.ready && view.replay.is_some(), "owed a replay");
    assert!(!view.rebuild_owed, "no baseline: the state is restored");
    assert!(
        view.owes().is_none(),
        "the replay covers the failed hand-overs"
    );
    assert!(view.loss_note.is_none());
    assert!(lane.owing(tokio::time::Instant::now()).is_empty());
    assert_eq!(
        view.outage.decode_queued, 3,
        "the decode is queued again all the same"
    );
}

/// KR-REQ-24.24 (the proof): the replay is proved by the host's report that the instance consumed
/// what was replayed, and by nothing else: the report is clean, comes after the restore, names
/// handles the window holds, and reaches the last piece sent of EACH source, since nothing orders
/// one source's consumption against the other's.
#[test]
fn kr_req_24_24_a_replay_is_proved_only_by_a_clean_report_that_reaches_each_sources_last_piece() {
    let binding = binding_of(72);
    let (lane, covered, above) = restored(binding);
    let last = [
        handle_of(&lane, binding, above[0].seq()),
        handle_of(&lane, binding, above[1].seq()),
    ];
    assert_eq!(
        lane.finish_replay(binding),
        Finish::Unproved,
        "nothing sent yet"
    );
    let sent = Sent {
        frames: 1,
        pieces: 1,
        bytes: 200,
    };
    send_all(&lane, binding, sent);
    let report = |native: &SourceEventHandle, terminal: &SourceEventHandle, clean, restores| {
        lane.consumed(
            binding,
            Cursor {
                native: Some(native.clone()),
                terminal: Some(terminal.clone()),
                clean,
            },
            restores,
        );
        lane.replay_proved(binding)
    };
    assert!(!lane.replay_proved(binding), "nothing was reported");
    assert!(
        !report(&last[0], &covered[1], true, 1),
        "the frame was consumed and the terminal output was not: the sources are not ordered"
    );
    assert!(
        !report(&covered[0], &last[1], true, 1),
        "and the other way round"
    );
    assert!(!report(&last[0], &last[1], false, 1), "not a prefix");
    let never = SourceEventHandle::new("src-never").unwrap();
    assert!(
        !report(&last[0], &never, true, 1),
        "a handle the window never held"
    );
    assert!(
        !report(&last[0], &last[1], true, 0),
        "a report made before the restore describes a state the restore replaced"
    );
    assert!(report(&last[0], &last[1], true, 1));

    // An entry that came while the proof was awaited is not covered: the replay goes on.
    let more = offer_news(&lane, &[binding], 100);
    assert_eq!(lane.finish_replay(binding), Finish::More);
    assert!(lane.view(binding).unwrap().replay.is_some());
    send_all(&lane, binding, sent);
    let again = handle_of(&lane, binding, more.seq());
    assert!(!lane.replay_proved(binding) || !report(&last[0], &last[1], true, 1));
    assert!(report(&again, &last[1], true, 1));
    assert!(matches!(lane.finish_replay(binding), Finish::Done(done, _) if done == sent));
    let view = lane.view(binding).unwrap();
    assert!(view.replay.is_none() && view.ready, "the binding is live");
}

/// KR-REQ-24.24 (a bounded wait): the host is given sixteen events at the observation deadline and
/// five seconds to report that the instance consumed what was replayed, counted from the last
/// piece's admission, and no longer.
#[test]
fn kr_req_24_24_the_wait_for_the_proof_is_bounded() {
    assert_eq!(PROOF_WAIT, Duration::from_millis(16 * 10 + 5_000));
    let binding = binding_of(73);
    let (lane, ..) = restored(binding);
    let now = tokio::time::Instant::now();
    assert!(
        !lane.replay_overdue(binding, now + PROOF_WAIT),
        "nothing waits for a report yet"
    );
    send_all(&lane, binding, Sent::default());
    let began = lane.view(binding).unwrap().replay.unwrap().done_at.unwrap();
    assert!(!lane.replay_overdue(binding, began + PROOF_WAIT - Duration::from_millis(1)));
    assert!(lane.replay_overdue(binding, began + PROOF_WAIT));
}

/// KR-REQ-24.24 (what a replay that does not hold costs): what the worker passes over or the lane
/// drops for the binding meanwhile is counted apart, and told only when the replay ends unclean,
/// since a replay that holds sends it. The binding is not ready, its state is gone, and the link
/// is asked to unbind it and register it again.
#[test]
fn kr_req_24_24_what_is_passed_over_during_a_replay_is_told_only_when_it_does_not_hold() {
    let binding = binding_of(74);
    let (lane, ..) = restored(binding);
    let late = offer_news(&lane, &[binding], 100);
    assert_eq!(
        lane.offerable(binding, &late),
        Offer::Counted,
        "counted, and no loss owed"
    );
    let view = lane.view(binding).unwrap();
    assert_eq!(view.outage.passed.events, 0, "not yet an outage");
    assert!(view.owes().is_none());
    assert_eq!(view.replay.unwrap().during.passed.events, 1);

    lane.abandon_replay(binding, NotRestored::CutShort);
    let view = lane.view(binding).unwrap();
    assert!(
        view.replay.is_none() && !view.ready,
        "nothing is offered until it is registered again"
    );
    assert_eq!(view.outage.passed.events, 1, "told now");
    assert_eq!(view.outage.not_restored, Some(NotRestored::CutShort));
    assert_eq!(lane.take_resets(), vec![binding]);
    assert!(lane.take_resets().is_empty());
    assert_eq!(
        lane.restore_of(binding, Digest256::from_bytes([7; 32]), 3)
            .err(),
        Some(NoRestore::NoState),
        "the state is disposed of: the fresh-instance path follows"
    );

    // A replay that holds sends what was passed over, and tells none of it.
    let other = binding_of(75);
    let (lane, _, above) = restored(other);
    let late = offer_news(&lane, &[other], 100);
    assert_eq!(lane.offerable(other, &late), Offer::Counted);
    send_all(
        &lane,
        other,
        Sent {
            frames: 2,
            pieces: 1,
            bytes: 300,
        },
    );
    lane.consumed(
        other,
        Cursor {
            native: Some(handle_of(&lane, other, late.seq())),
            terminal: Some(handle_of(&lane, other, above[1].seq())),
            clean: true,
        },
        1,
    );
    assert!(matches!(lane.finish_replay(other), Finish::Done(..)));
    let view = lane.view(other).unwrap();
    assert_eq!(view.outage.passed.events, 0, "the replay sent it");
    assert!(view.ready && view.replay.is_none());
}

// -- writers under a replaced registration ----------------------------------------------------

/// KR-REQ-24.24: a snapshot that is owed to a registration that has been replaced is not asked for
/// under it. A reset also owes a baseline and meets the loss numbers, so the older registration is
/// refused there for want of anything owed; a registration made again with no reset keeps what the
/// view owes, and only its number tells the older one from the newer.
#[test]
fn kr_req_24_24_a_snapshot_owed_to_an_older_registration_is_not_asked() {
    let now = tokio::time::Instant::now();

    // After a reset: nothing is owed any more, whichever registration asks.
    let binding = binding_of(80);
    let (lane, older) = ready_lane_with_ticket(binding);
    assert!(
        lane.lose(&older, "the runtime did not answer".to_owned())
            .is_some()
    );
    let owed = lane.owing(now);
    assert_eq!(owed.len(), 1, "one binding owes a snapshot");
    assert_eq!(owed[0].ticket, older);
    let through = owed[0].through;
    assert!(lane.snapshot_due(&older, through), "owed, and asked for");
    lane.all_not_ready();
    lane.began_connection();
    lane.set_ready_for_rebuild(binding, lane.connection(), registration(2), 0, 0);
    assert!(
        !lane.snapshot_due(&older, through),
        "a reset owes a baseline and no snapshot"
    );

    // Registered again with no reset: the snapshot is still owed, to the registration that follows.
    let binding = binding_of(81);
    let (lane, older) = ready_lane_with_ticket(binding);
    assert!(
        lane.lose(&older, "the runtime did not answer".to_owned())
            .is_some()
    );
    let through = lane.owing(now)[0].through;
    lane.all_not_ready();
    let fresh = lane.set_ready(binding, lane.connection(), registration(2));
    assert!(
        !lane.snapshot_due(&older, through),
        "the snapshot owed to the older registration was asked for under it"
    );
    assert!(
        lane.snapshot_due(&fresh, through),
        "the registration that follows is owed it"
    );
}

/// KR-REQ-24.24: a checkpoint that was begun for a registration is not held once that registration
/// has been replaced, whatever the window would take, and a number the link holds that is older than
/// the view's begins none.
#[test]
fn kr_req_24_24_a_checkpoint_answered_for_an_older_registration_is_not_held() {
    let now = tokio::time::Instant::now();
    let binding = binding_of(82);
    let (lane, ticket) = ready_lane_with_ticket(binding);
    offer_news(&lane, &[binding], 100);
    let checkpoint = checkpoint_of(&lane, &ticket);

    // The binding is registered again, and what the window holds is built afresh.
    lane.all_not_ready();
    lane.began_connection();
    lane.set_ready_for_rebuild(binding, lane.connection(), registration(2), 0, 0);
    let after = offer_news(&lane, &[binding], 100);
    let at = handle_of(&lane, binding, after.seq());
    let held = lane.holds();
    assert!(
        !lane.hold(&checkpoint, held_at(Some(at), None, 10)),
        "a state asked for under the older registration was held for the newer one"
    );
    assert_eq!(lane.holds(), held, "nothing was held");

    // The link's number is the registration it made, and an older one begins no checkpoint.
    let binding = binding_of(83);
    let (lane, first) = ready_lane_with_ticket(binding);
    let second = lane.set_ready(binding, lane.connection(), registration(2));
    lane.offered(&second, now);
    assert!(
        lane.begin_checkpoint(binding, first.number(), now)
            .is_none(),
        "a checkpoint was begun under the older number"
    );
    assert!(
        lane.begin_checkpoint(binding, second.number(), now)
            .is_some(),
        "the registration that stands begins one"
    );
}

/// KR-REQ-24.24: a loss is counted, or recorded and noted, in one section with the window's hole for
/// it, and lands on the registration that was current when it ran, over every source it names, under
/// one loss number and one note.
#[test]
fn kr_req_24_24_a_loss_is_counted_and_recorded_in_one_section() {
    let native = Tally {
        events: 2,
        bytes: 2048,
        first_seq: Some(3),
        last_seq: Some(4),
    };
    let terminal = Tally {
        events: 1,
        bytes: 512,
        first_seq: Some(7),
        last_seq: Some(7),
    };
    let parts = [(Stream::Native, native), (Stream::Terminal, terminal)];

    // Whatever registration the view holds when the lane has dropped something, a registration
    // that replays holds the state: it is owed no snapshot for a loss that was recorded before it,
    // and carries no note of one.
    let replay_owes_nothing = |view: &View, when: &str| {
        assert!(
            view.replay.is_none() || (view.owes().is_none() && view.loss_note.is_none()),
            "a replay installed {when} owes a snapshot"
        );
    };

    // A ready binding is owed a snapshot, once, under one note, and the window has both holes.
    let binding = binding_of(87);
    let (lane, _) = ready_lane_with_ticket(binding);
    assert!(lane.dropped(binding, &parts), "recorded on a view: told");
    let view = lane.view(binding).expect("a view");
    assert_eq!(view.lost_seq, 1, "one loss number for both sources");
    assert_eq!(view.loss_note, Some(dropped_note(&parts)));
    replay_owes_nothing(&view, "between the count and the record");
    assert_eq!(view.owes(), Some(1));
    assert_eq!(view.outage.dropped, Tally::default(), "nothing is counted");
    assert_eq!(holes_of(&lane, binding).len(), 2);

    // A replay that is installed after the loss was recorded owes nothing for it.
    lane.set_ready_for_replay(binding, lane.connection(), registration(2), 0, 0);
    let view = lane.view(binding).expect("a view");
    assert!(view.replay.is_some(), "the replay stands");
    replay_owes_nothing(&view, "after the record");
    assert_eq!(view.owes(), None);
    assert_eq!(view.lost_seq, 1, "the loss number stays");

    // A binding that replays holds the state: it is counted in the replay's own tally, and told
    // nothing and owed nothing.
    let binding = binding_of(88);
    let (lane, ..) = restored(binding);
    assert!(!lane.dropped(binding, &parts), "counted: nothing to tell");
    let view = lane.view(binding).expect("a view");
    assert_eq!(view.lost_seq, 0, "no loss number");
    replay_owes_nothing(&view, "before the count");
    assert_eq!(view.owes(), None);
    assert_eq!(view.outage.dropped, Tally::default());
    let replay = view.replay.expect("the replay stands");
    assert_eq!(replay.during.dropped.events, 3);
    assert_eq!(holes_of(&lane, binding).len(), 2);

    // A binding the lane has no view of is told nothing, and the window still has the hole.
    let binding = binding_of(89);
    let lane = replaying_lane();
    assert!(!lane.dropped(binding, &parts[..1]));
    assert!(lane.view(binding).is_none());
    assert_eq!(holes_of(&lane, binding).len(), 1);
}

/// KR-REQ-24.24: the writers an offer ends in, the snapshot's outcome writers, the forget and a
/// replay's refill write nothing under a registration that has been replaced, and act under the one
/// that follows; and a snapshot's outcome carries the number the client answered under, and records
/// nothing where it is not the ticket's.
#[test]
fn kr_req_24_24_a_terminal_writer_under_a_replaced_registration_writes_nothing() {
    let now = tokio::time::Instant::now();
    let binding = binding_of(84);
    let (lane, _) = ready_lane_with_ticket(binding);
    let entry = offer_news(&lane, &[binding], 100);
    let Offer::Now(older, _) = lane.offerable(binding, &entry) else {
        panic!("the binding is offered the entry");
    };
    lane.began_connection();
    let fresh = lane.set_ready_for_rebuild(binding, lane.connection(), registration(2), 0, 0);
    let view = |lane: &ObservationLane| lane.view(binding).expect("a view");

    lane.offered(&older, now);
    assert_eq!(
        view(&lane).offered_since_checkpoint,
        0,
        "an offer counted under the older registration"
    );
    lane.go_silent(&older, now);
    assert!(
        !view(&lane).is_silent(now),
        "the older registration silenced the newer one"
    );
    assert!(
        lane.lose(&older, "the runtime did not answer".to_owned())
            .is_none(),
        "the older registration recorded a loss"
    );
    assert_eq!(view(&lane).lost_seq, 0);
    lane.go_silent(&fresh, now);
    assert!(view(&lane).is_silent(now), "the newer one is silenced");
    lane.answered(&older);
    assert!(
        view(&lane).silence.is_some(),
        "the older registration ended the newer one's silence"
    );

    // The same four, under the registration that stands.
    lane.answered(&fresh);
    assert!(view(&lane).silence.is_none(), "answered ends the silence");
    lane.offered(&fresh, now);
    assert_eq!(view(&lane).offered_since_checkpoint, 1);
    assert_eq!(
        lane.lose(&fresh, "the runtime did not answer".to_owned()),
        Some(1)
    );

    // The snapshot's outcome writers and the forget, called with the replaced registration's own
    // ticket and number, write nothing: the ticket alone says that registration is gone.
    let owed = view(&lane).owes().expect("the loss is owed");
    assert_eq!(
        lane.snapshot_answered(&older, older.number(), owed),
        None,
        "the older registration's answer was taken"
    );
    assert_eq!(
        view(&lane).owes(),
        Some(owed),
        "the older registration's answer marked the loss answered"
    );
    lane.snapshot_failed(&older, older.number(), now);
    assert!(
        view(&lane).snapshot_retry.is_none(),
        "the older registration's failure was taken"
    );
    lane.forget_for(&older);
    assert!(
        lane.view(binding).is_some(),
        "the older registration forgot the newer one's view"
    );
    lane.snapshot_failed(&fresh, fresh.number(), now);
    assert!(
        view(&lane).snapshot_retry.is_some(),
        "the registration that stands records its failure"
    );
    assert!(
        lane.snapshot_answered(&fresh, fresh.number(), owed)
            .is_some(),
        "the registration that stands records its answer"
    );
    assert_eq!(view(&lane).owes(), None);
    lane.forget_for(&fresh);
    assert!(
        lane.view(binding).is_none(),
        "the registration that stands forgets its view"
    );

    // A snapshot's outcome under another number than the ticket's records nothing.
    let other = binding_of(90);
    let (lane, ticket) = ready_lane_with_ticket(other);
    assert!(
        lane.lose(&ticket, "the runtime did not answer".to_owned())
            .is_some()
    );
    let through = lane.view(other).and_then(|view| view.owes()).expect("owed");
    let stray = registration(99);
    assert_eq!(
        lane.snapshot_answered(&ticket, stray, through),
        None,
        "an answer under another number was taken"
    );
    assert_eq!(lane.view(other).and_then(|view| view.owes()), Some(through));
    lane.snapshot_failed(&ticket, stray, now);
    assert!(
        lane.view(other).unwrap().snapshot_retry.is_none(),
        "a failure under another number was taken"
    );
    lane.snapshot_failed(&ticket, ticket.number(), now);
    assert!(lane.view(other).unwrap().snapshot_retry.is_some());
    assert!(
        lane.snapshot_answered(&ticket, ticket.number(), through)
            .is_some()
    );
    assert_eq!(lane.view(other).and_then(|view| view.owes()), None);

    // A replay's refill under the replaced registration's ticket leaves the room of the replay
    // that replaced it as it was.
    let replayed = binding_of(91);
    let (lane, ..) = restored(replayed);
    let older = replaying_ticket(&lane, replayed);
    let fresh = lane.set_ready_for_replay(replayed, lane.connection(), registration(3), 0, 0);
    let replay = lane.replay_of(replayed).expect("a replay");
    lane.replay_stepped(
        &fresh,
        Stepped {
            number: fresh.number(),
            progress: replay.progress,
            last: replay.last,
            sent: Sent::default(),
            free: 0,
            complete: false,
        },
    );
    let room = || lane.replay_of(replayed).expect("a replay").free;
    assert_eq!(room(), 0, "the step left no room");
    lane.replay_refilled(&older);
    assert_eq!(
        room(),
        0,
        "the older registration refilled the newer replay"
    );
    lane.replay_refilled(&fresh);
    assert_ne!(room(), 0, "the registration that stands is refilled");
}

/// KR-REQ-24.24: the lane counts a notification taken while the plugin runtime is away, or while a
/// baseline is owed, in the same decision that says it is not offered, with no ticket, and counts a
/// request in neither.
#[test]
fn kr_req_24_24_an_outage_notification_is_counted_by_the_decision_while_the_runtime_is_away() {
    let lane = ObservationLane::new();
    lane.set_wanted(true, true);
    let binding = binding_of(85);
    lane.began_connection();
    lane.set_ready(binding, lane.connection(), registration(1));
    lane.all_not_ready();

    lane.push_native(news(100), 1);
    let first = lane.take().entry.expect("an entry waits");
    lane.finish(&first);
    assert_eq!(lane.offerable(binding, &first), Offer::Counted);
    let outage = lane.view(binding).expect("the view stays").outage;
    assert_eq!(outage.passed.events, 1, "the entry is in the outage once");
    assert_eq!(outage.passed.bytes, 100);

    // A binding that is ready and owes its baseline is counted the same.
    lane.began_connection();
    lane.set_ready_for_rebuild(binding, lane.connection(), registration(2), 0, 0);
    lane.push_native(news(200), 1);
    let second = lane.take().entry.expect("an entry waits");
    lane.finish(&second);
    assert_eq!(lane.offerable(binding, &second), Offer::Counted);
    let outage = lane.view(binding).expect("a view").outage;
    assert_eq!(outage.passed.events, 2);
    assert_eq!(outage.passed.bytes, 300);

    // A request is not counted: the baseline gives it if it is still pending.
    lane.push_native(request(400), 1);
    let asked = lane.take().entry.expect("an entry waits");
    lane.finish(&asked);
    assert!(asked.is_authoritative());
    assert_eq!(lane.offerable(binding, &asked), Offer::Skip);
    assert_eq!(
        lane.view(binding).expect("a view").outage.passed.events,
        2,
        "a request was counted"
    );
}

/// KR-REQ-24.24: a replay step that made no call to the client carries the ticket's own number and
/// is applied under it, an empty replay among them; a step whose last call was made under an older
/// number does nothing.
#[test]
fn kr_req_24_24_a_replay_step_that_made_no_client_call_is_applied_under_the_ticket() {
    let binding = binding_of(86);
    let (lane, ..) = restored(binding);
    let ticket = replaying_ticket(&lane, binding);
    let replay = lane.replay_of(binding).expect("a replay");
    lane.replay_stepped(
        &ticket,
        Stepped {
            number: ticket.number(),
            progress: replay.progress,
            last: replay.last,
            sent: Sent::default(),
            free: replay.free,
            complete: true,
        },
    );
    assert!(
        lane.replay_of(binding).expect("a replay").done_at.is_some(),
        "an empty replay ends under the ticket"
    );

    // The last call of the step was made under the registration before.
    let other = binding_of(91);
    let (lane, ..) = restored(other);
    let ticket = replaying_ticket(&lane, other);
    let before = lane.replay_of(other).expect("a replay");
    let mut far = before.progress;
    lane.replay_step(other, &mut far, u64::MAX)
        .expect("the window holds everything above the state");
    assert_ne!(far, before.progress, "the step moves");
    lane.replay_stepped(
        &ticket,
        Stepped {
            number: registration(1),
            progress: far,
            last: far,
            sent: Sent {
                frames: 1,
                pieces: 1,
                bytes: 200,
            },
            free: 0,
            complete: true,
        },
    );
    let replay = lane.replay_of(other).expect("a replay");
    assert_eq!(
        replay.progress, before.progress,
        "a step under an older number moved the replay"
    );
    assert!(
        replay.done_at.is_none(),
        "a step under an older number ended it"
    );
    assert_eq!(replay.sent, before.sent);
}

fn replay_with_two_pieces() -> (Arc<ObservationLane>, BrokerBindingId) {
    let binding = binding_of(81);
    let (lane, ticket) = ready_lane_with_ticket(binding);
    let first = offer_news(&lane, &[binding], 40);
    let covered = handle_of(&lane, binding, first.seq());
    let checkpoint = checkpoint_of(&lane, &ticket);
    assert!(lane.hold(&checkpoint, held_at(Some(covered), None, 10)));
    offer_span(&lane, &[binding], 137);
    offer_news(&lane, &[binding], 63);
    (Arc::new(lane), binding)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn privacy_counts_a_step_before_the_pump_can_receive_it() {
    let (lane, binding) = replay_with_two_pieces();
    let mut privacy = ObservationPrivacy::over(Arc::clone(&lane));
    let (arrived, resume) = lane.pause_extracted_replay();
    let source = Arc::clone(&lane);
    let (start, wait) = std::sync::mpsc::channel();
    let bound = Duration::from_secs(15);
    let extracting = tokio::task::spawn_blocking(move || {
        let mut progress = source.replay_start(binding);
        wait.recv_timeout(bound).expect("start extraction");
        source
            .replay_step(binding, &mut progress, 1024)
            .expect("step")
    });
    assert_eq!(privacy.outstanding(), Ok(0));
    start.send(()).expect("start");
    tokio::time::timeout(bound, arrived)
        .await
        .expect("extraction deadline")
        .expect("extracted");
    let generation = PrivacyGeneration::new(1);
    privacy.fence(generation).expect("fence");
    privacy.remove_retained(generation).expect("clear windows");
    assert!(lane.window_of(binding).is_none());
    let during = privacy.outstanding();
    resume.send(()).expect("resume");
    let step = tokio::time::timeout(bound, extracting)
        .await
        .expect("return deadline")
        .expect("step returned");
    assert_eq!(step.pieces.len(), 2);
    assert_eq!(during, Ok(200), "cleanup missed extracted pieces");
    assert_eq!(privacy.outstanding(), Ok(200));
    drop(step);
    assert_eq!(privacy.outstanding(), Ok(0));
}

#[test]
fn replay_clones_share_one_charge_until_the_last_copy_drops() {
    let (lane, binding) = replay_with_two_pieces();
    let mut progress = lane.replay_start(binding);
    let first = lane
        .replay_step(binding, &mut progress, 137)
        .expect("first");
    assert_eq!(first.pieces.len(), 1);
    let copy = first.clone();
    let second = lane
        .replay_step(binding, &mut progress, 1024)
        .expect("second");
    assert_eq!(second.pieces.len(), 1);
    assert_eq!(
        lane.batches_in_flight(),
        200,
        "each replay step needs one charge"
    );
    drop(first);
    assert_eq!(
        lane.batches_in_flight(),
        200,
        "the copy still holds the first piece"
    );
    drop(second);
    assert_eq!(lane.batches_in_flight(), 137);
    drop(copy);
    assert_eq!(lane.batches_in_flight(), 0);
}
