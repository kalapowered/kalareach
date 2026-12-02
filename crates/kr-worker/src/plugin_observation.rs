//! The pump: what the worker offers the components that observe, and how.
//!
//! The pseudo-terminal's read loop and the gateway's reader push what they have onto the broker's
//! observation lane and carry on (`crate::broker::observation`). This task takes entries off the
//! lane, in the order they were pushed, and makes the calls. It is the only place in the worker that
//! offers an observation to a component, and it is the only place that waits for one.
//!
//! # Which call, and why
//!
//! * An upstream frame goes by [`PluginClient::deliver`], awaited here and never in a producer. It is
//!   written in order and answered with what the component's queue did with it, so a request the
//!   upstream is waiting on is known to have been taken or known not to have been. Waiting is
//!   bounded: a runtime that does not answer is passed over for a while (and every frame passed over
//!   is a counted loss) rather than waited for once for each frame.
//! * A span of terminal output goes by [`PluginClient::offer`], which never waits: it joins a bounded
//!   queue and a task of the client's writes it. A full queue is an immediate refusal.
//!
//! # What a loss costs
//!
//! What a ready component is not offered is a loss, and a loss is numbered. A request frame skipped
//! because its request was answered, taken by the native client, marked as sent, or left behind by
//! its source while it waited is not offered, and is not a loss. A binding that has lost something
//! is owed a snapshot, and gets one before it is offered anything else: the snapshot is requested
//! for the number of the loss current when it is asked for and discharges that number, so a loss
//! that arrives while it runs asks for another. What the component has missed is put in the
//! binding's component report, where a person reads it, as counts and never as content.
//!
//! The lane gives the pump a loss with the first entry that is newer than it, and all of what it lost
//! where none waits: the loss is applied and its snapshot taken before the entry is offered, and
//! what is lost while that runs, or is newer than the entry because the lane lost it while a
//! request waited, is applied with a later entry.
//!
//! # A component that starts again
//!
//! A component registered again after the plugin runtime was lost is a new instance with no state.
//! Where the link restored a state the lane held for it (see the next section) the pump replays to
//! it what the window holds above that state; otherwise the worker gives it no state, and what it
//! holds is what the broker holds. Between the loss and the
//! registration the pump takes entries off the lane for such a binding and counts them as passed
//! over, and what the lane drops for it is counted as dropped: neither is a loss that owes a snapshot,
//! since the component holds nothing of them. When it is registered the binding is owed its baseline,
//! the requests the broker still holds as pending for it, in the order it recorded them
//! ([`crate::broker::Broker::rebuild_of`]). The pump gives the baseline once every entry older than
//! the registration has been taken and counted, and before the first entry at or after it is
//! offered; a request the baseline gave, or left out, is not offered again from the lane. What the
//! component was given and what it was not is put in its report.
//!
//! # What is kept for a component that starts again
//!
//! On a session that can replay (a connection over the fourth plugin host protocol to a host whose
//! writer is open) the pump records each entry it takes off the lane in the window of every binding
//! that would be offered it, before it asks whether the binding is ready, and offers the entry under
//! the handles the window gave it ([`crate::broker::window`]). What the lane lost for those
//! bindings is a hole in their windows. A session that cannot replay records nothing.
//!
//! # The replay
//!
//! A binding restored from its held state is offered nothing live until its replay has ended:
//! what the pump takes off the lane for it goes into the window and is counted apart. The replay
//! sends the window's pieces above what the state covers in the order they were produced, a step of
//! at most a mebibyte for each binding in each turn, each piece by [`PluginClient::deliver_paced`]
//! and awaited, within the room the host's queue says it has. It ends when the host reports that the
//! instance consumed the last piece it sent of each source, which is the only proof the worker takes;
//! that report is waited for, for a bounded time, after the last piece and after any piece that
//! fills the queue. A replay that the window can no longer vouch for, that the host refused or
//! dropped, that a change of privacy mode ended, or that the host did not confirm in time ends
//! without holding: the binding is unbound and registered again, and is given the baseline. A
//! connection that is lost ends nothing: the state stays held, and the next registration restores
//! it again.
//!
//! Between the two sources there is no order, and none is claimed. Within a source the order is the
//! order produced, and a snapshot is asked for after a loss and before any later entry is handed to
//! the binding.
//!
//! What a snapshot is ordered after is what the client has written. The pump asks for it once the
//! client holds no event that has been handed over and not written, and the client keeps an event
//! in its count until its write is over, so the snapshot request is written after every event the
//! pump handed over before it (or, on a connection that has ended, refused), and the runtime reads
//! them in that order. The runtime queues an event
//! when it reads it, takes the queue in batches of sixteen and answers a snapshot request between
//! batches, so the component may not have observed the older events when it is asked for the
//! snapshot. That is not claimed: the snapshot is the component's view of what it held when it ran,
//! and each observation after it draws the view again.
//!
//! Every call the pump makes is made on the connection it was handed, and what the call came to is
//! recorded only while that connection is still the runtime's: an answer from a connection the link
//! has let go says nothing about the binding the link registered on its replacement.

use std::collections::BTreeMap;
use std::sync::{Arc, Weak};
use std::time::Duration;

use kr_plugin_service::client::{
    Admitted, Handoff, MAX_OFFERED_EVENT_BYTES, PluginClient, RegistrationNo, Under,
};
use kr_plugin_service::error::ServiceError;
use kr_plugin_service::vocabulary::{Admission, BindingId, ScopedSourceEvent, SourceProvenance};
use kr_protocol::ids::{BrokerBindingId, SourceEventHandle};
use tokio::time::Instant;

use crate::broker::Broker;
use crate::broker::component::ComponentNote;
#[cfg(feature = "testing")]
use crate::broker::observation::Pause;
use crate::broker::observation::{
    Audience, Entry, Finish, LaneLoss, NativeFrame, NotRestored, ObservationLane, Offer, Owed,
    PIECE_BYTES, REPLAY_STEP_BYTES, Seen, Source, Stepped, Tally, Ticket, dropped_note,
};
use crate::broker::rebuild::{Recovery, Stop};
use crate::broker::window::{Broken, Piece, Place, Stream};

/// How long a snapshot is given to reach its component.
pub const CALL_WAIT: Duration = Duration::from_secs(5);

/// How long the pump waits for what the client already holds to be written before it asks for a
/// snapshot.
const HAND_OFF_BARRIER: Duration = Duration::from_secs(1);

/// How long the pump leaves a replay that could not take its next step (the runtime was away) before
/// it looks at it again.
const REPLAY_RETRY: Duration = Duration::from_millis(100);

/// What an event costs beyond its bytes on the wire: its envelope, handle and identifier.
pub(crate) const EVENT_ENVELOPE_BYTES: u64 = 1024;

/// Returns true when an event of `bytes` bytes, for the request `request_id` where it is one, is
/// too large for the plugin runtime to take in one event.
#[must_use]
pub(crate) fn exceeds_one_event(bytes: usize, request_id: Option<&str>) -> bool {
    bytes as u64 + EVENT_ENVELOPE_BYTES + request_id.map_or(0, |id| id.len() as u64)
        > MAX_OFFERED_EVENT_BYTES
}

/// The runtime's name for a binding.
pub fn service_id(binding_id: BrokerBindingId) -> BindingId {
    BindingId::new(binding_id.get())
}

/// Reads the result of a client call as the registration `number` made it: an answer or a failure
/// that was made under another number is [`ServiceError::RegistrationEnded`], since the caller's
/// registration is not the one the client wrote it for.
pub(crate) fn held_under<T>(
    result: Result<Under<T>, Under<ServiceError>>,
    number: RegistrationNo,
) -> Result<T, ServiceError> {
    match result {
        Ok(answer) => answer
            .checked(number)
            .ok_or(ServiceError::RegistrationEnded),
        Err(failure) => Err(failure
            .checked(number)
            .unwrap_or(ServiceError::RegistrationEnded)),
    }
}

/// Returns the registration number the client made the result of a call under, read before
/// [`held_under`] takes the result.
fn under_of<T>(result: &Result<Under<T>, Under<ServiceError>>) -> RegistrationNo {
    match result {
        Ok(answer) => answer.registration(),
        Err(failure) => failure.registration(),
    }
}

/// Runs for as long as the broker lives.
pub async fn pump(broker: Weak<Broker>) {
    let Some(lane) = broker.upgrade().map(|broker| broker.observation()) else {
        return;
    };
    loop {
        let Some(strong) = broker.upgrade() else {
            return;
        };
        #[cfg(feature = "testing")]
        if lane.held_by_a_test() {
            drop(strong);
            lane.idle(None).await;
            continue;
        }
        let taken = lane.take();
        if let Some(loss) = taken.loss {
            apply_loss(&strong, &lane, &loss);
        }
        // A baseline is read after every entry older than the component's view has been taken and
        // counted, and before the first entry at or after it is offered.
        let at = taken.entry.as_ref().map(Entry::seq);
        for ticket in lane.rebuilds_due(at, Instant::now()) {
            rebuild(&strong, &lane, ticket).await;
        }
        // One step of each replay in each turn, so that one binding's replay does not starve the
        // others after the runtime was lost.
        let mut stepped = false;
        for ticket in lane.replaying() {
            stepped |= replay(&strong, &lane, ticket).await;
        }
        snapshots(&strong, &lane).await;
        match taken.entry {
            Some(entry) => {
                offer(&strong, &lane, &entry).await;
                lane.finish(&entry);
            }
            None => {
                // A binding that became due for a snapshot while another's was being taken is
                // asked at once, not when something else wakes the pump.
                if stepped
                    || (strong.component_calls().client().is_some()
                        && !lane.owing(Instant::now()).is_empty())
                {
                    continue;
                }
                // A replay with something to send that could not be sent is looked at again soon;
                // one that waits for the runtime's report is looked at when the report comes or the
                // wait is over.
                let replays = lane
                    .next_replay(Instant::now())
                    .map(|wait| if wait.is_zero() { REPLAY_RETRY } else { wait });
                let wait = match (lane.next_due(Instant::now()), replays) {
                    (Some(due), Some(replay)) => Some(due.min(replay)),
                    (due, replay) => due.or(replay),
                };
                drop(strong);
                lane.idle(wait).await;
            }
        }
    }
}

/// Turns what the lane lost into a loss for each binding that would have been offered it.
///
/// A binding is told what it would have been offered and nothing else: the terminal's output if it
/// takes the terminal, and the frames of the one package whose table read them if it is that
/// package's binding. A binding whose component started again, and has not been given its baseline
/// yet, is told what it was not given by the baseline's words and not as a loss.
fn apply_loss(broker: &Broker, lane: &ObservationLane, loss: &LaneLoss) {
    let mut owed: BTreeMap<BrokerBindingId, Vec<(Stream, Tally)>> = BTreeMap::new();
    if loss.terminal.events > 0 {
        for binding in broker.retaining(Audience::Terminal) {
            owed.entry(binding)
                .or_default()
                .push((Stream::Terminal, loss.terminal));
        }
    }
    for native in &loss.native {
        for binding in broker.retaining(Audience::Native {
            instance: native.instance,
            package: Some(&native.package),
        }) {
            owed.entry(binding)
                .or_default()
                .push((Stream::Native, native.tally));
        }
    }
    for (binding, parts) in owed {
        // The lane records the window's holes and the binding's part in one section: a component
        // whose runtime is away, or that is owed its baseline, holds nothing of what the lane
        // dropped, and it is counted in its outage; the others are owed a snapshot, and told once.
        if lane.dropped(binding, &parts) {
            broker.note_component(
                binding,
                ComponentNote::Loss(format!(
                    "{}; a fresh snapshot is owed",
                    dropped_note(&parts)
                )),
            );
        }
    }
}

/// Returns true while `client` is the connection the link holds: what a call on it came to is
/// recorded only then.
fn current(broker: &Broker, client: &Arc<PluginClient>) -> bool {
    broker
        .component_calls()
        .client()
        .is_some_and(|held| Arc::ptr_eq(&held, client))
}

/// Records that the component of the registration the ticket names has missed something.
fn lost(broker: &Broker, lane: &ObservationLane, ticket: &Ticket, what: String) {
    if lane.lose(ticket, what.clone()).is_some() {
        broker.note_component(
            ticket.binding(),
            ComponentNote::Loss(format!("{what}; a fresh snapshot is owed")),
        );
    }
}

/// Asks for the snapshot every ready binding that has lost something is owed.
async fn snapshots(broker: &Broker, lane: &ObservationLane) {
    let owing = lane.owing(Instant::now());
    if owing.is_empty() {
        return;
    }
    for Owed { ticket, through } in owing {
        let binding = ticket.binding();
        let Some(client) = broker.component_calls().client() else {
            return;
        };
        // The lane is asked again after each wait: what the list says was true when it was made.
        if !lane.snapshot_due(&ticket, through) {
            continue;
        }
        // A snapshot is asked for after what the client already holds has been written, so that the
        // request reaches the runtime after the events handed over before it. A client that has not
        // written them all is asked again after a wait that grows, and the binding is passed over
        // until then.
        if !written(&client).await {
            // No call was made, so the failure is under the ticket's own number.
            if current(broker, &client) {
                lane.snapshot_failed(&ticket, ticket.number(), Instant::now());
            }
            continue;
        }
        if !lane.snapshot_due(&ticket, through) {
            continue;
        }
        let result = client
            .snapshot(service_id(binding), ticket.number(), CALL_WAIT)
            .await;
        let under = under_of(&result);
        let answer = held_under(result, ticket.number());
        if !current(broker, &client) {
            continue;
        }
        match answer {
            // The registration the snapshot was owed under has ended, and nothing was written for
            // it: the binding is looked at again from the lane. The runtime's loss and the end of a
            // replay make the lane's view of the binding not ready, and a reset replaces its
            // registration; a later turn finds the newer registration once the link has made it
            // ready. The lane's own loss of an entry ends no registration: the view stays ready.
            Err(ServiceError::RegistrationEnded) => {}
            Ok(called) => {
                lane.answered(&ticket);
                if let Some(what) = lane.snapshot_answered(&ticket, under, through) {
                    let said = if called.answered() {
                        "a fresh snapshot was taken"
                    } else {
                        "the component declined a fresh snapshot"
                    };
                    broker.note_component(binding, ComponentNote::Loss(format!("{what}; {said}")));
                }
            }
            Err(ServiceError::Disabled { .. }) => lane.forget_for(&ticket),
            Err(_) => lane.snapshot_failed(&ticket, under, Instant::now()),
        }
        #[cfg(feature = "testing")]
        lane.paused_at(Pause::SnapshotGiven(binding)).await;
    }
}

/// Waits, for a bounded time, until the client has finished with every event handed over to it, and
/// says whether it has. The client counts an event until its write is over or the event is
/// refused, and nothing but this task hands it events, so each event has finished its write or its
/// refusal when this answers true. A snapshot requested after that is written after the events
/// that were written, or refused where the connection or its registration has ended.
async fn written(client: &PluginClient) -> bool {
    let until = Instant::now() + HAND_OFF_BARRIER;
    while client.offered_bytes() > 0 {
        if Instant::now() >= until {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    true
}

/// Offers one entry to every binding that may be offered it.
///
/// Whether a binding may be offered it is read again before each hand-over, and so is the
/// connection to the runtime: a call that waited for an answer may have been made while a grant was
/// withdrawn or the runtime was lost.
///
/// A binding whose component is not offered the entry because the plugin runtime is away, or
/// because it is owed its baseline, is counted as passed over by the lane's own decision, in the
/// section that makes it, from what is read then: a wait for an earlier binding's hand-over may have
/// lasted past a loss.
async fn offer(broker: &Broker, lane: &ObservationLane, entry: &Entry) {
    for binding in broker.retaining(entry.audience()) {
        // Kept for the component that starts again before anything asks whether the binding is
        // ready, and offered under the handles the window gave it.
        let handles = lane.capture(binding, entry, fresh_handle);
        let Some((client, ticket, seen)) = offerable(broker, lane, binding, entry) else {
            continue;
        };
        // A request recorded before the baseline was read was given with it or left out of it.
        if let Source::Native(frame) = &entry.source
            && frame
                .recorded
                .is_some_and(|recorded| recorded.place < seen.recorded_from)
        {
            continue;
        }
        // A request recorded after the baseline was read is asked about again here: it can be
        // answered, or left behind by its source, between its recording and this hand-over.
        if let Source::Native(frame) = &entry.source
            && let Some(recorded) = &frame.recorded
            && !broker.still_pending(recorded.resource_id, recorded.generation)
        {
            continue;
        }
        if seen.silent {
            lost(
                broker,
                lane,
                &ticket,
                "an observation was passed over while the plugin runtime was not answering"
                    .to_owned(),
            );
            continue;
        }
        // A component that is owed a snapshot is offered nothing until it has had it; what it was
        // going to be offered is one more thing it missed.
        if seen.owes {
            lost(
                broker,
                lane,
                &ticket,
                "an observation was passed over while a fresh snapshot was owed".to_owned(),
            );
            continue;
        }
        // The connection's words are withheld before the hand-over, not after the answer: a
        // delivery that is written and then times out may still be observed.
        lane.expose(binding, entry.private);
        match &entry.source {
            Source::Native(frame) => {
                deliver_frame(
                    broker,
                    lane,
                    &client,
                    ticket,
                    frame,
                    entry,
                    handles.as_deref(),
                )
                .await;
            }
            Source::Terminal(bytes) => {
                offer_terminal(
                    broker,
                    lane,
                    &client,
                    ticket,
                    bytes,
                    entry,
                    handles.as_deref(),
                );
            }
        }
        #[cfg(feature = "testing")]
        lane.paused_at(Pause::OfferedTo(binding)).await;
    }
}

/// Returns the connection to the runtime, the ticket and what the lane read of the view that a
/// binding is offered `entry` through, or nothing where it is not offered it: the component is not
/// registered and ready, the entry is older than its view, it is owed its baseline or a replay
/// (what it is given then is what the broker holds), the binding does not observe the entry, or the
/// runtime is away.
///
/// The lane is asked first, and counts the entry in its decision where the component is away: the
/// pump runs this while the runtime may be gone, and a turn with no client still reaches the
/// decision. The client is taken second. A view that was read before a registration was replaced is
/// not a hazard to the entry, since every call carries the ticket's number and the client refuses
/// it at the write once that registration has ended.
fn offerable(
    broker: &Broker,
    lane: &ObservationLane,
    binding: BrokerBindingId,
    entry: &Entry,
) -> Option<(Arc<PluginClient>, Ticket, Seen)> {
    let Offer::Now(ticket, seen) = lane.offerable(binding, entry) else {
        return None;
    };
    let client = broker.component_calls().client()?;
    broker
        .observing(entry.audience())
        .contains(&binding)
        .then_some((client, ticket, seen))
}

/// Gives a binding's component, which started again, the requests the broker holds for it, and puts
/// in its report what it was given and what it was not.
///
/// The baseline is given to one registration: the one the ticket names, which the lane found owed
/// it when the pump found the baseline due. The client is taken here, once, before the first
/// request is handed over, and every request goes through it. The two are read at different times:
/// a runtime lost and replaced after the ticket was issued, and before the client is taken here, is
/// the new runtime's client with the old registration's ticket. So each request is checked against
/// both, the client for a runtime replaced since it was taken and the lane for a binding
/// registered again since the ticket was issued. Everything else is read again before each request
/// is handed over, and no wait is made while the broker's lock is held. A runtime that cannot be
/// reached, or that was replaced while a request was handed over, leaves the baseline owed to the
/// registration that follows; any other answer ends it, and what was not given is counted: the
/// request the runtime refused or did not answer about under its own cause, and those after it as
/// not offered.
async fn rebuild(broker: &Broker, lane: &ObservationLane, ticket: Ticket) {
    let binding = ticket.binding();
    // The registration number of the baseline's last call, which is the ticket's where it made none.
    let mut under = ticket.number();
    let Some(client) = broker.component_calls().client() else {
        return;
    };
    let mut recovery = Recovery::default();
    let mut boundary = 0;
    if let Some(read) = broker.rebuild_of(binding) {
        boundary = read.boundary;
        recovery.baseline = true;
        recovery.unavailable = read.unavailable;
        recovery.oversized = read.oversized;
        recovery.over_cap = read.over_cap;
        let audience = Audience::Native {
            instance: read.instance,
            package: Some(&read.package),
        };
        let mut offers = read.offers.into_iter();
        while let Some(given) = offers.next() {
            if !(current(broker, &client) && lane.rebuild_owed_on(&ticket))
                || !broker.observing(audience).contains(&binding)
            {
                return;
            }
            // Answered, or left behind by the source, while an earlier request was handed over.
            if !broker.still_pending(given.resource_id, given.generation) {
                continue;
            }
            // The connection's words are withheld before the hand-over, not after the answer, and
            // for the privacy state the request was recorded in.
            lane.expose(binding, given.private);
            let result = client
                .deliver(service_id(binding), ticket.number(), &given.event)
                .await;
            under = under_of(&result);
            let answer = held_under(result, ticket.number());
            if !current(broker, &client) {
                return;
            }
            let left = offers.len() as u64;
            match answer {
                // The registration the baseline is owed under has ended and nothing was written
                // for it: the baseline stays owed, to the registration that follows.
                Err(ServiceError::RegistrationEnded) => return,
                Ok(Admission::Queued | Admission::QueuedWithGap { .. }) => {
                    recovery.given += 1;
                    recovery.approvals += u64::from(given.approval);
                    lane.offered(&ticket, Instant::now());
                    lane.answered(&ticket);
                    #[cfg(feature = "testing")]
                    lane.paused_at(Pause::BaselineGiven(recovery.given)).await;
                }
                Ok(Admission::Refused { .. }) => {
                    recovery.stop(Stop::Refused, left);
                    break;
                }
                Err(ServiceError::CallerDeadline { .. }) => {
                    recovery.stop(Stop::Unanswered, left);
                    lane.go_silent(&ticket, Instant::now());
                    break;
                }
                Err(ServiceError::Unavailable { .. }) => return,
                Err(ServiceError::Disabled { .. }) => {
                    lane.forget_for(&ticket);
                    return;
                }
                Err(_) => {
                    recovery.stop(Stop::Refused, left);
                    break;
                }
            }
        }
    }
    let Some(outage) = lane.finish_rebuild(&ticket, under, boundary) else {
        return;
    };
    let told = Recovery {
        passed: outage.passed,
        terminal: outage.terminal,
        dropped: outage.dropped,
        decode_queued: outage.decode_queued,
        decode_full: outage.decode_full,
        not_restored: outage.not_restored,
        ..recovery
    };
    broker.note_component(binding, ComponentNote::Recovery(told.words()));
}

/// The event a replay sends for one piece of the window: the frame, or the piece of the span, under
/// the handle it first went out under.
fn event_for_replay(piece: &Piece) -> ScopedSourceEvent {
    match &piece.entry.source {
        Source::Native(frame) => ScopedSourceEvent::new(
            piece.handle.clone(),
            SourceProvenance::NativeProtocol,
            piece.entry.at_ms,
            frame.request_id.clone(),
            Arc::clone(&frame.bytes),
        ),
        Source::Terminal(bytes) => {
            let from = (piece.piece * PIECE_BYTES).min(bytes.len());
            let to = (from + PIECE_BYTES).min(bytes.len());
            ScopedSourceEvent::new(
                piece.handle.clone(),
                SourceProvenance::TerminalScrape,
                piece.entry.at_ms,
                None,
                bytes[from..to].to_vec(),
            )
        }
    }
}

/// Takes one step of a binding's replay: gives its restored component, in the order they were
/// produced, the events the window holds above what the state covers, within the room the plugin
/// runtime's queue says it has; and ends the replay when the runtime has reported that the instance
/// consumed what was sent. Returns true when something was sent or the replay ended.
///
/// Every piece goes by [`PluginClient::deliver_paced`], awaited before the next, and never by
/// [`PluginClient::offer`], so the room the queue reports is the room it has. Where it has no room
/// for the next piece, the step ends and waits for the runtime to report what it consumed, as it
/// does after the last piece, and goes on from there with the queue empty of what was sent.
///
/// A replay that cannot go on because the window lost something above the state, because the
/// runtime refused or dropped an event, because privacy mode changed or because the runtime did not
/// confirm what was sent in time, ends without holding: the link is asked to unbind the binding and
/// register it again, and the binding is given what the broker holds for it. A connection that was
/// lost ends nothing: the binding's state stays held, and the link restores it on the next one.
async fn replay(broker: &Broker, lane: &ObservationLane, ticket: Ticket) -> bool {
    let binding = ticket.binding();
    let Some(state) = lane.replay_of(binding) else {
        return false;
    };
    let Some(client) = broker.component_calls().client() else {
        return false;
    };
    if lane.connection() != state.connection {
        return false;
    }
    if state.done_at.is_some() {
        return match lane.finish_replay(binding) {
            Finish::Done(sent, outage) => {
                // Told only on the runtime's report: what the component was given is what it
                // confirmed it observed.
                let told = Recovery {
                    restored: Some(sent),
                    decode_queued: outage.decode_queued,
                    decode_full: outage.decode_full,
                    ..Recovery::default()
                };
                broker.note_component(binding, ComponentNote::Recovery(told.words()));
                true
            }
            Finish::More => {
                // What was sent has been consumed, so the queue holds none of it.
                lane.replay_refilled(&ticket);
                true
            }
            Finish::Unproved if lane.replay_overdue(binding, Instant::now()) => {
                lane.abandon_replay(binding, NotRestored::Unconfirmed);
                true
            }
            Finish::Unproved => false,
        };
    }
    if lane.is_private() || lane.privacy_epoch() != state.epoch {
        lane.abandon_replay(binding, NotRestored::Interrupted);
        return true;
    }
    let mut probe = state.progress;
    let step = match lane.replay_step(binding, &mut probe, state.free.min(REPLAY_STEP_BYTES)) {
        Ok(step) => step,
        Err(Broken) => {
            lane.abandon_replay(binding, NotRestored::CutShort);
            return true;
        }
    };
    // What this step holds is charged against the windows until it is dropped: the window may
    // evict its own references to it while the pieces are awaited.
    let _batch = lane.begin_batch(step.pieces.iter().map(Piece::payload_len).sum());
    let mut progress = state.progress;
    let mut last = state.last;
    let mut sent = state.sent;
    let mut free = state.free;
    // The registration number of the step's last call, which is the ticket's where it made none.
    let mut number = ticket.number();
    let mut moved = false;
    let mut stopped = false;
    let mut room = true;
    for piece in &step.pieces {
        if !current(broker, &client) {
            stopped = true;
            break;
        }
        if lane.is_private()
            || lane.privacy_epoch() != state.epoch
            || !broker.observing(piece.entry.audience()).contains(&binding)
        {
            lane.abandon_replay(binding, NotRestored::Interrupted);
            return true;
        }
        // The window may have lost or evicted an entry above the state while an earlier piece was
        // awaited: what the component is owed is then more than the window can vouch for, and the
        // replay ends here, not after the pieces this step still holds.
        let mut probe = progress;
        if lane.replay_step(binding, &mut probe, 0).is_err() {
            lane.abandon_replay(binding, NotRestored::CutShort);
            return true;
        }
        let place = Place {
            seq: piece.entry.seq(),
            piece: piece.piece,
        };
        // A request answered, or left behind by its source, since it was recorded is not given
        // again; the component is no worse off for it.
        if let Source::Native(frame) = &piece.entry.source
            && let Some(recorded) = &frame.recorded
            && !broker.still_pending(recorded.resource_id, recorded.generation)
        {
            progress.set(piece.stream, place);
            moved = true;
            continue;
        }
        if let Source::Native(frame) = &piece.entry.source
            && exceeds_one_event(frame.bytes.len(), frame.request_id.as_deref())
        {
            lane.abandon_replay(binding, NotRestored::Interrupted);
            return true;
        }
        let event = event_for_replay(piece);
        let cost = event.queue_bytes();
        if cost > free {
            room = false;
            break;
        }
        // The connection's words are withheld before the hand-over, not after the answer.
        lane.expose(binding, piece.entry.private);
        let result = client
            .deliver_paced(service_id(binding), ticket.number(), &event)
            .await;
        number = under_of(&result);
        let answer = held_under(result, ticket.number());
        if !current(broker, &client) {
            stopped = true;
            break;
        }
        match answer {
            // The registration the replay is for has ended and nothing was written for it: the
            // lane is left as it is, and the registration that follows is made ready afresh.
            Err(ServiceError::RegistrationEnded) => return false,
            Ok(Admitted {
                admission: Admission::Queued,
                free_bytes,
            }) => {
                match piece.stream {
                    Stream::Native => sent.frames += 1,
                    Stream::Terminal => sent.pieces += 1,
                }
                sent.bytes = sent.bytes.saturating_add(piece.payload_len());
                progress.set(piece.stream, place);
                last.set(piece.stream, place);
                free = free_bytes.unwrap_or_else(|| free.saturating_sub(cost));
                lane.offered(&ticket, Instant::now());
                lane.answered(&ticket);
                moved = true;
                #[cfg(feature = "testing")]
                lane.paused_at(Pause::ReplayGiven(sent.frames + sent.pieces))
                    .await;
            }
            // The runtime made room by dropping something, refused the piece or did not answer:
            // what the component holds is not what the window says.
            Ok(_) | Err(ServiceError::CallerDeadline { .. } | ServiceError::Protocol { .. }) => {
                lane.abandon_replay(binding, NotRestored::Interrupted);
                return true;
            }
            // The link loses the runtime and registers the binding again.
            Err(ServiceError::Unavailable { .. }) => {
                stopped = true;
                break;
            }
            Err(ServiceError::Disabled { .. }) => {
                lane.forget_for(&ticket);
                return true;
            }
            Err(_) => {
                lane.abandon_replay(binding, NotRestored::Interrupted);
                return true;
            }
        }
    }
    // Nothing was sent and the first piece does not fit the whole queue: it can never be given.
    if !room && sent.frames + sent.pieces == 0 {
        lane.abandon_replay(binding, NotRestored::Interrupted);
        return true;
    }
    let done = !stopped && (room && step.complete || !room);
    lane.replay_stepped(
        &ticket,
        Stepped {
            number,
            progress,
            last,
            sent,
            free,
            complete: done,
        },
    );
    moved || done
}

fn fresh_handle() -> Option<SourceEventHandle> {
    SourceEventHandle::new(format!("src-{}", kr_ipc::new_uuid())).ok()
}

/// Delivers one upstream frame, and learns what the component's queue did with it. `handles` are
/// the handles the window gave the entry, where it recorded it.
async fn deliver_frame(
    broker: &Broker,
    lane: &ObservationLane,
    client: &Arc<PluginClient>,
    ticket: Ticket,
    frame: &NativeFrame,
    entry: &Entry,
    handles: Option<&[SourceEventHandle]>,
) {
    let binding = ticket.binding();
    // Named by what it is and never by what it says: a request's identifier is the upstream's own
    // string, and this goes into a report a person reads.
    let named = if frame.request_id.is_some() {
        "a request"
    } else {
        "a frame"
    };
    let Some(handle) = handles
        .and_then(<[SourceEventHandle]>::first)
        .cloned()
        .or_else(|| frame.handle.clone())
        .or_else(fresh_handle)
    else {
        return;
    };
    if exceeds_one_event(frame.bytes.len(), frame.request_id.as_deref()) {
        lost(
            broker,
            lane,
            &ticket,
            format!("{named} is larger than the plugin runtime takes in one event"),
        );
        return;
    }
    let event = ScopedSourceEvent::new(
        handle,
        SourceProvenance::NativeProtocol,
        entry.at_ms,
        frame.request_id.clone(),
        Arc::clone(&frame.bytes),
    );
    let answer = held_under(
        client
            .deliver(service_id(binding), ticket.number(), &event)
            .await,
        ticket.number(),
    );
    if !current(broker, client) {
        return;
    }
    match answer {
        Ok(Admission::Queued | Admission::QueuedWithGap { .. }) => {
            lane.offered(&ticket, Instant::now());
            lane.answered(&ticket);
        }
        // The registration the entry was offered under has ended and nothing was written for it:
        // the entry was not handed to a component that does not hold it, and the registration that
        // follows starts from its own baseline or replay.
        Err(ServiceError::RegistrationEnded) => {}
        Ok(Admission::Refused { .. }) => lost(
            broker,
            lane,
            &ticket,
            format!("the plugin runtime's queue could not take {named}"),
        ),
        Err(ServiceError::CallerDeadline { .. } | ServiceError::Unavailable { .. }) => {
            lost(
                broker,
                lane,
                &ticket,
                format!("the plugin runtime did not answer when {named} was offered"),
            );
            lane.go_silent(&ticket, Instant::now());
        }
        Err(ServiceError::Disabled { .. }) => lane.forget_for(&ticket),
        Err(_) => lost(
            broker,
            lane,
            &ticket,
            format!("the plugin runtime refused {named}"),
        ),
    }
}

/// Offers one span of terminal output, in pieces, without waiting for anything. `handles` are the
/// handles the window gave the pieces, where it recorded the entry.
fn offer_terminal(
    broker: &Broker,
    lane: &ObservationLane,
    client: &Arc<PluginClient>,
    ticket: Ticket,
    bytes: &[u8],
    entry: &Entry,
    handles: Option<&[SourceEventHandle]>,
) {
    let binding = ticket.binding();
    for (at, piece) in bytes.chunks(PIECE_BYTES).enumerate() {
        let Some(handle) = handles
            .and_then(|handles| handles.get(at))
            .cloned()
            .or_else(fresh_handle)
        else {
            return;
        };
        let event = ScopedSourceEvent::new(
            handle,
            SourceProvenance::TerminalScrape,
            entry.at_ms,
            None,
            piece.to_vec(),
        );
        match client.offer(service_id(binding), ticket.number(), &event) {
            Handoff::Accepted => lane.offered(&ticket, Instant::now()),
            Handoff::Refused { .. } => {
                lost(
                    broker,
                    lane,
                    &ticket,
                    "terminal output was refused by the full hand-off to the plugin runtime"
                        .to_owned(),
                );
                return;
            }
            Handoff::TooLarge { .. } | Handoff::Unavailable => {
                lost(
                    broker,
                    lane,
                    &ticket,
                    "terminal output could not be handed to the plugin runtime".to_owned(),
                );
                return;
            }
        }
    }
}
