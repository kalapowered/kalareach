//! What a component that starts again is given, and what the worker tells of it.
//!
//! When the plugin runtime is lost, every component on it is lost with it, and the component the
//! link registers afterwards is a new instance with no state. The worker gives it a state it saved
//! before the loss only where it also knows what the state covers and holds every event above that
//! (the replay of `crate::plugin_observation`); a state of unknown coverage cannot be made to hold
//! exactly the requests the broker holds unresolved (a request answered since stays in it, and a
//! request it holds is held twice when the worker gives it again). Otherwise the worker gives it
//! what the broker holds instead: every request that is still pending, once each, in the order the
//! broker recorded them, under the handle the broker holds each by. An interpreted request's bytes
//! come from its decoder entry, which keeps the original whole after the retained frame is
//! released; an uninterpreted request's come from the retained frame. Nothing comes from a terminal
//! span, the semantic log or a screen: none of them can say what is still pending.
//!
//! [`Broker::rebuild_of`] reads under the broker's lock and calls no mutator. Every wait is made by
//! the pump (`crate::plugin_observation`) after the lock is dropped. The worker then tells a person
//! what the component was given and what it was not: counts, never content.

use kr_plugin_service::vocabulary::{ScopedSourceEvent, SourceProvenance};
use kr_protocol::ids::{
    ApplicationInstanceId, BrokerBindingId, PendingResourceId, SourceEventHandle, SourceGeneration,
};

use crate::plugin_observation::exceeds_one_event;

use super::encode::source_event_of;
use super::observation::{Audience, NotRestored, Sent, Tally};
use super::{Broker, MAX_RETAINED_FRAME_BYTES, MAX_RETAINED_FRAMES, PackageIdentity};

/// One pending request, as a component that starts again is given it.
#[derive(Debug)]
pub struct Offer {
    /// The request.
    pub resource_id: PendingResourceId,
    /// The source generation the request was recorded under: it is given only while the instance is
    /// still at it.
    pub generation: SourceGeneration,
    /// The request as the upstream sent it, under the handle the broker holds it by.
    pub event: ScopedSourceEvent,
    /// True when the broker already holds the request as a verified interpretation.
    pub approval: bool,
    /// Whether privacy mode stood when the request was recorded.
    pub private: bool,
}

/// What the broker holds of one binding's pending requests, to be given to its component.
#[derive(Debug)]
pub struct Rebuild {
    /// The instance the binding is bound to.
    pub instance: ApplicationInstanceId,
    /// The package the binding runs: the only package whose requests it is given.
    pub package: PackageIdentity,
    /// Where the broker's recording stood when this was read: a request recorded before it is in
    /// `offers` or is not given, and one recorded after it is offered live.
    pub boundary: u64,
    /// The requests to give, oldest first.
    pub offers: Vec<Offer>,
    /// Requests the worker could not read: no retained frame, a decoder entry from another
    /// generation or that the store could not read.
    pub unavailable: u64,
    /// Requests too large for the plugin runtime to take in one event: they take no place against
    /// the bound on what is given at once.
    pub oversized: u64,
    /// Requests left out for the bound on what is given at once.
    pub over_cap: u64,
}

impl Broker {
    /// Reads the requests the broker holds for a binding's component that starts again.
    ///
    /// Returns nothing for a binding that is not offered the connector's upstream frames: it has no
    /// requests to be given. A request is read only when it is still unanswered ([`super::arbitration::Pending::is_unanswered`]:
    /// pending, or claimed for a rich answer that is not marked as sent), was recorded under the
    /// instance's current source generation, is of a kind a component may be offered, belongs to the
    /// binding's package, and is held by handle. Requests are read in the order the broker recorded
    /// them. At most [`MAX_RETAINED_FRAMES`] are read and [`MAX_RETAINED_FRAME_BYTES`] of event
    /// bytes, which are the broker's own bounds on what it holds; the rest are counted.
    #[must_use]
    pub fn rebuild_of(&self, binding_id: BrokerBindingId) -> Option<Rebuild> {
        let state = self.state();
        let binding = state.bindings.get(&binding_id)?;
        let instance_id = binding.application_instance_id;
        let package = binding.package();
        let audience = Audience::Native {
            instance: instance_id,
            package: Some(&package),
        };
        if !state.retains(binding, audience, false) {
            return None;
        }
        let instance = state.instances.get(&instance_id)?;
        let boundary = state.arbitration.next_recorded();
        let mut fill = Fill::default();
        for pending in state.arbitration.in_recorded_order() {
            let resource = &pending.resource;
            // Unanswered only: pending, or claimed for a rich answer that is not marked as sent,
            // since that claim can go back after this read. One the host performs itself is claimed
            // when it is recorded and was never offered to a component.
            if resource.application_instance_id != instance_id
                || !pending.is_unanswered()
                || resource.source_generation != instance.source_generation
                || !resource.classification.declared
                || resource.classification.carries_credentials()
            {
                continue;
            }
            let Some(handle) = pending.source.as_ref() else {
                continue;
            };
            let read = if resource.interpretation_verified {
                interpreted(
                    &state.ledger,
                    resource,
                    handle,
                    &package,
                    instance.source_generation,
                )
            } else {
                uninterpreted(instance, resource, handle, &package)
            };
            fill.add(
                resource.resource_id,
                resource.source_generation,
                pending.made_in_privacy,
                read,
            );
        }
        Some(Rebuild {
            instance: instance_id,
            package,
            boundary,
            offers: fill.offers,
            unavailable: fill.unavailable,
            oversized: fill.oversized,
            over_cap: fill.over_cap,
        })
    }

    /// Returns true while a request is still unanswered (pending, or claimed for a rich answer that
    /// is not marked as sent) and the instance is still at the source generation it was recorded
    /// under: asked before each request is given, since a request can be answered, or its frames can
    /// be left behind, while an earlier one is being delivered.
    #[must_use]
    pub fn still_pending(
        &self,
        resource_id: PendingResourceId,
        generation: SourceGeneration,
    ) -> bool {
        let state = self.state();
        state.arbitration.get(resource_id).is_some_and(|pending| {
            let unanswered = pending.is_unanswered();
            unanswered
                && state
                    .instances
                    .get(&pending.resource.application_instance_id)
                    .is_some_and(|instance| instance.source_generation == generation)
        })
    }
}

/// What reading the requests has gathered, and the bounds on what is given at once.
#[derive(Default)]
struct Fill {
    offers: Vec<Offer>,
    bytes: usize,
    unavailable: u64,
    oversized: u64,
    over_cap: u64,
}

impl Fill {
    /// Takes what reading one request came to. A request counts against the bounds only when it
    /// could be given: another package's request is not this component's at all, one whose bytes
    /// could not be read is counted as that, and one too large for one event is counted as that,
    /// however many have been given before it.
    fn add(
        &mut self,
        resource_id: PendingResourceId,
        generation: SourceGeneration,
        private: bool,
        read: Read,
    ) {
        let (event, approval) = match read {
            Read::OtherPackage => return,
            Read::Unavailable => {
                self.unavailable += 1;
                return;
            }
            Read::Given(event, approval) => (event, approval),
        };
        if exceeds_one_event(event.bytes.len(), event.request_id.as_deref()) {
            self.oversized += 1;
            return;
        }
        if self.offers.len() >= MAX_RETAINED_FRAMES
            || self.bytes.saturating_add(event.bytes.len()) > MAX_RETAINED_FRAME_BYTES
        {
            self.over_cap += 1;
            return;
        }
        self.bytes += event.bytes.len();
        self.offers.push(Offer {
            resource_id,
            generation,
            event,
            approval,
            private,
        });
    }
}

/// What reading one request came to.
enum Read {
    /// The event to give, and whether the broker already holds the request as an approval.
    Given(ScopedSourceEvent, bool),
    /// The request belongs to another package.
    OtherPackage,
    /// The bytes could not be read.
    Unavailable,
}

/// Reads a request the broker holds as a verified interpretation, from its decoder entry.
fn interpreted(
    ledger: &super::ledger::Ledger,
    resource: &kr_protocol::gateway::PendingResource,
    handle: &SourceEventHandle,
    package: &PackageIdentity,
    generation: SourceGeneration,
) -> Read {
    match ledger.decoding(resource.resource_id) {
        Ok(Some(entry)) if PackageIdentity::of_entry(&entry) != *package => Read::OtherPackage,
        Ok(Some(entry)) if entry.source_generation == generation => Read::Given(
            source_event_of(handle.clone(), resource.recorded_at.get(), &entry),
            true,
        ),
        _ => Read::Unavailable,
    }
}

/// Reads a request nothing has interpreted, from the frame the instance retained.
fn uninterpreted(
    instance: &super::Instance,
    resource: &kr_protocol::gateway::PendingResource,
    handle: &SourceEventHandle,
    package: &PackageIdentity,
) -> Read {
    match instance.frames.get(handle) {
        Some(held) if held.recorder.as_ref() != Some(package) => Read::OtherPackage,
        Some(held) if held.frame.generation == instance.source_generation => Read::Given(
            ScopedSourceEvent::new(
                handle.clone(),
                SourceProvenance::NativeProtocol,
                held.frame.received_at.get(),
                Some(resource.request.upstream.as_str().to_owned()),
                held.frame.shared(),
            ),
            false,
        ),
        _ => Read::Unavailable,
    }
}

/// How the runtime ended the hand-over of a binding's requests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    /// It refused a request.
    Refused,
    /// It did not answer about a request.
    Unanswered,
}

/// Everything the worker tells of one binding's component starting again.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Recovery {
    /// Whether the binding is offered the connector's upstream frames, so that the requests the
    /// broker holds were given to it.
    pub baseline: bool,
    /// Requests given.
    pub given: u64,
    /// Of those, requests the broker already holds as verified interpretations.
    pub approvals: u64,
    /// Requests that could not be given because their bytes could not be read.
    pub unavailable: u64,
    /// Requests that could not be given because they are too large for one event.
    pub oversized: u64,
    /// Requests left out for the bound on what is given at once.
    pub over_cap: u64,
    /// Requests the plugin runtime refused: the one it refused, and no other.
    pub refused: u64,
    /// Requests the plugin runtime did not answer about, which may have been given: the one it did
    /// not answer about, and no other.
    pub unanswered: u64,
    /// Requests that came after a refused or an unanswered one, which the worker did not offer.
    pub not_offered: u64,
    /// Upstream frames the worker passed over while the plugin runtime was away, with their bytes.
    pub passed: Tally,
    /// Spans of terminal output the worker passed over, with their bytes.
    pub terminal: Tally,
    /// Observations the worker's queue dropped for want of room, with their bytes.
    pub dropped: Tally,
    /// Requests queued to be decoded again.
    pub decode_queued: u64,
    /// Requests that could not be queued to be decoded again because the queue was full.
    pub decode_full: u64,
    /// What was replayed to a component whose state was restored from a checkpoint, where the
    /// plugin runtime confirmed it was observed.
    pub restored: Option<Sent>,
    /// Why a state that was held for the component did not hold, where a restore was tried.
    pub not_restored: Option<NotRestored>,
}

/// Returns `one` for a count of one and `many` for any other.
const fn noun(count: u64, one: &'static str, many: &'static str) -> &'static str {
    if count == 1 { one } else { many }
}

/// What a confirmed replay says: how much of each source was sent to the restored component.
fn restored_words(sent: Sent) -> String {
    let restored = "the plugin runtime was lost and the component's state was restored from a \
                    checkpoint";
    if sent.frames + sent.pieces == 0 {
        return format!(
            "{restored}; nothing after the last event it had consumed needed to be replayed"
        );
    }
    format!(
        "{restored}; {} upstream {} and {} terminal {} ({} bytes) after the last event it had \
         consumed were replayed and the runtime confirmed they were observed",
        sent.frames,
        noun(sent.frames, "frame", "frames"),
        sent.pieces,
        noun(sent.pieces, "piece", "pieces"),
        sent.bytes
    )
}

/// Why a state that was held for a component did not hold: the sentence that leads the restart's
/// words.
const fn not_restored_words(why: NotRestored) -> &'static str {
    match why {
        NotRestored::Refused => "the component's state could not be restored from a checkpoint",
        NotRestored::CutShort => {
            "the component's state was restored from a checkpoint, but the replay was cut short \
             because events arrived faster than they could be sent"
        }
        NotRestored::Unconfirmed => {
            "the component's state was restored from a checkpoint, but the runtime did not \
             confirm that the replay was observed"
        }
        NotRestored::Interrupted => {
            "the component's state was restored from a checkpoint, but the replay ended before it \
             was confirmed"
        }
    }
}

impl Recovery {
    /// Counts the end of a hand-over: the one request the runtime refused or did not answer about
    /// under its own cause, and the `left` requests after it, which are not offered, under theirs.
    pub fn stop(&mut self, why: Stop, left: u64) {
        match why {
            Stop::Refused => self.refused += 1,
            Stop::Unanswered => self.unanswered += 1,
        }
        self.not_offered += left;
    }

    /// The words a binding's report carries: counts, never content.
    #[must_use]
    pub fn words(&self) -> String {
        // A restored component was given what it had missed by the replay, which the runtime
        // confirmed: nothing of a baseline or of what was passed over applies.
        if let Some(sent) = self.restored {
            let mut parts = vec![restored_words(sent)];
            self.decode_words(&mut parts);
            return parts.join("; ");
        }
        let mut parts = Vec::new();
        if let Some(why) = self.not_restored {
            parts.push(not_restored_words(why).to_owned());
        }
        parts.push(
            "started again after the plugin runtime was lost, with no state or history from \
             before the loss"
                .to_owned(),
        );
        if self.baseline {
            self.baseline_words(&mut parts);
        }
        let mut passed = Vec::new();
        if self.passed.events > 0 {
            passed.push(format!(
                "{} upstream {} ({} bytes)",
                self.passed.events,
                noun(self.passed.events, "frame", "frames"),
                self.passed.bytes
            ));
        }
        if self.terminal.events > 0 {
            passed.push(format!(
                "{} terminal {} ({} bytes)",
                self.terminal.events,
                noun(self.terminal.events, "span", "spans"),
                self.terminal.bytes
            ));
        }
        // One clause for the time the runtime was away: what the worker passed over, and what its
        // queue dropped.
        let mut away = Vec::new();
        if !passed.is_empty() {
            away.push(format!(
                "passed over {}, which the component was never given",
                passed.join(" and ")
            ));
        }
        if self.dropped.events > 0 {
            away.push(format!(
                "dropped {} {} ({} bytes) because its queue was full",
                self.dropped.events,
                noun(self.dropped.events, "observation", "observations"),
                self.dropped.bytes
            ));
        }
        if !away.is_empty() {
            parts.push(format!(
                "while the runtime was away the worker {}",
                away.join(", and ")
            ));
        }
        self.decode_words(&mut parts);
        parts.join("; ")
    }

    /// What became of the requests that were queued to be decoded again.
    fn decode_words(&self, parts: &mut Vec<String>) {
        if self.decode_queued > 0 {
            parts.push(format!(
                "{} pending {} {} queued to be decoded again",
                self.decode_queued,
                noun(self.decode_queued, "request", "requests"),
                noun(self.decode_queued, "was", "were")
            ));
        }
        if self.decode_full > 0 {
            parts.push(format!(
                "{} pending {} could not be queued to be decoded again because the decode queue \
                 was full",
                self.decode_full,
                noun(self.decode_full, "request", "requests")
            ));
        }
    }

    /// A restart after a long outage that says all it usually says: the most the broker gives, and
    /// five-digit counts of what was passed over and dropped. For the cases that bound a report.
    #[cfg(test)]
    pub(super) fn after_a_long_outage() -> Self {
        let tally = |events, bytes| Tally {
            events,
            bytes,
            ..Tally::default()
        };
        Self {
            baseline: true,
            given: 64,
            approvals: 64,
            passed: tally(99_999, 99_999_999),
            terminal: tally(99_999, 99_999_999),
            dropped: tally(99_999, 9_999_999),
            decode_queued: 8,
            decode_full: 56,
            ..Self::default()
        }
    }

    /// A restart's words with a clause for every way a request is left out, and every tally of what
    /// was passed over and dropped at `u64::MAX`, which its counters can reach. The counts of
    /// requests have five digits by assumption, since nothing limits how many requests the broker
    /// holds. For the cases that bound a report.
    #[cfg(test)]
    pub(super) fn with_every_clause() -> Self {
        let widest = Tally {
            events: u64::MAX,
            bytes: u64::MAX,
            ..Tally::default()
        };
        Self {
            unavailable: 99_999,
            oversized: 99_999,
            over_cap: 99_999,
            refused: 64,
            unanswered: 64,
            not_offered: 64,
            passed: widest,
            terminal: widest,
            dropped: widest,
            ..Self::after_a_long_outage()
        }
    }

    fn baseline_words(&self, parts: &mut Vec<String>) {
        let left_out = self.unavailable
            + self.oversized
            + self.over_cap
            + self.refused
            + self.not_offered
            + self.unanswered;
        if self.given == 0 && left_out == 0 {
            parts.push("the worker had no pending request to give it".to_owned());
        }
        if self.given > 0 {
            let mut text = format!(
                "the worker gave it {} pending {} from its own records, oldest first",
                self.given,
                noun(self.given, "request", "requests")
            );
            if self.approvals > 0 {
                if self.given == 1 {
                    text.push_str(", already read as an approval");
                } else {
                    text.push_str(&format!(
                        ", {} of them already read as {}",
                        self.approvals,
                        noun(self.approvals, "an approval", "approvals")
                    ));
                }
            }
            parts.push(text);
        }
        // One sentence, one count for each cause. The requests after a refused or an unanswered one
        // are not offered, so they are left out under a cause of their own. A request the runtime
        // did not answer about may have been given, so it is not among those left out.
        let mut causes = Vec::new();
        if self.unavailable > 0 {
            causes.push(format!(
                "{} whose bytes could not be used",
                self.unavailable
            ));
        }
        if self.oversized > 0 {
            causes.push(format!("{} too large for one event", self.oversized));
        }
        if self.over_cap > 0 {
            causes.push(format!(
                "{} over the limit of {MAX_RETAINED_FRAMES} requests or 4 MiB",
                self.over_cap
            ));
        }
        if self.refused > 0 {
            causes.push(format!("{} refused by the runtime", self.refused));
        }
        if self.not_offered > 0 {
            causes.push(format!(
                "{} not offered after an earlier one failed",
                self.not_offered
            ));
        }
        if let Some((last, earlier)) = causes.split_last() {
            let list = if earlier.is_empty() {
                last.clone()
            } else {
                format!("{} and {last}", earlier.join(", "))
            };
            parts.push(format!("pending requests left out: {list}"));
        }
        if self.unanswered > 0 {
            parts.push(format!(
                "{} not confirmed as given because the runtime did not answer",
                self.unanswered
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tally(events: u64, bytes: u64) -> Tally {
        Tally {
            events,
            bytes,
            ..Tally::default()
        }
    }

    #[test]
    fn kr_req_24_24_a_confirmed_replay_says_what_was_replayed_and_nothing_of_a_baseline() {
        let words = Recovery {
            restored: Some(Sent {
                frames: 3,
                pieces: 2,
                bytes: 300,
            }),
            decode_queued: 1,
            // What a restored component was not given is replayed to it, so none of it is told.
            baseline: true,
            given: 4,
            passed: tally(9, 900),
            dropped: tally(1, 10),
            ..Recovery::default()
        }
        .words();
        assert!(
            words.starts_with(
                "the plugin runtime was lost and the component's state was restored from a \
                 checkpoint; 3 upstream frames and 2 terminal pieces (300 bytes) after the last \
                 event it had consumed were replayed and the runtime confirmed they were observed"
            ),
            "{words}"
        );
        assert!(
            words.ends_with("1 pending request was queued to be decoded again"),
            "{words}"
        );
        for absent in ["no state or history", "gave it", "passed over", "dropped"] {
            assert!(!words.contains(absent), "{absent} in {words}");
        }
        let one = Recovery {
            restored: Some(Sent {
                frames: 1,
                pieces: 1,
                bytes: 1,
            }),
            ..Recovery::default()
        }
        .words();
        assert!(
            one.contains("1 upstream frame and 1 terminal piece (1 bytes)"),
            "{one}"
        );
    }

    #[test]
    fn kr_req_24_24_a_state_that_did_not_hold_is_told_apart_from_a_plain_restart() {
        let plain = Recovery {
            baseline: true,
            given: 1,
            ..Recovery::default()
        };
        for (why, said) in [
            (
                NotRestored::Refused,
                "the component's state could not be restored from a checkpoint",
            ),
            (
                NotRestored::CutShort,
                "events arrived faster than they could be sent",
            ),
            (
                NotRestored::Unconfirmed,
                "the runtime did not confirm that the replay was observed",
            ),
            (
                NotRestored::Interrupted,
                "the replay ended before it was confirmed",
            ),
        ] {
            let words = Recovery {
                not_restored: Some(why),
                ..plain.clone()
            }
            .words();
            // The reason comes first, and part A's sentences follow it unchanged.
            assert!(words.contains(said), "{words}");
            assert!(words.ends_with(&format!("; {}", plain.words())), "{words}");
        }
        assert!(!plain.words().contains("checkpoint"));
    }

    #[test]
    fn a_restart_with_nothing_to_give_says_so_and_that_the_earlier_history_is_gone() {
        let words = Recovery {
            baseline: true,
            ..Recovery::default()
        }
        .words();
        assert_eq!(
            words,
            "started again after the plugin runtime was lost, with no state or history from \
             before the loss; the worker had no pending request to give it"
        );
    }

    #[test]
    fn a_decoder_that_takes_no_frames_is_not_told_it_was_given_requests() {
        let words = Recovery {
            baseline: false,
            ..Recovery::default()
        }
        .words();
        assert_eq!(
            words,
            "started again after the plugin runtime was lost, with no state or history from \
             before the loss"
        );
    }

    #[test]
    fn what_was_given_and_what_was_passed_over_are_counted_apart() {
        let words = Recovery {
            baseline: true,
            given: 1,
            approvals: 1,
            passed: tally(2, 310),
            ..Recovery::default()
        }
        .words();
        assert_eq!(
            words,
            "started again after the plugin runtime was lost, with no state or history from \
             before the loss; the worker gave it 1 pending request from its own records, oldest first, \
             already read as an approval; while the runtime was away the worker passed over \
             2 upstream frames (310 bytes), which the component was never given"
        );
        let words = Recovery {
            baseline: true,
            given: 3,
            approvals: 2,
            passed: tally(1, 10),
            terminal: tally(4, 2000),
            dropped: tally(1, 90),
            ..Recovery::default()
        }
        .words();
        assert!(
            words.contains(
                "the worker gave it 3 pending requests from its own records, oldest first, 2 of \
                 them already read as approvals"
            ),
            "{words}"
        );
        assert!(
            words.ends_with(
                "; while the runtime was away the worker passed over 1 upstream frame (10 bytes) \
                 and 4 terminal spans (2000 bytes), which the component was never given, and \
                 dropped 1 observation (90 bytes) because its queue was full"
            ),
            "{words}"
        );
        let dropped_only = Recovery {
            dropped: tally(3, 90),
            ..Recovery::default()
        }
        .words();
        assert!(
            dropped_only.ends_with(
                "; while the runtime was away the worker dropped 3 observations (90 bytes) because \
                 its queue was full"
            ),
            "{dropped_only}"
        );
    }

    #[test]
    fn each_reason_a_request_was_not_given_has_its_own_clause() {
        let words = Recovery {
            baseline: true,
            unavailable: 1,
            oversized: 2,
            over_cap: 3,
            refused: 1,
            not_offered: 4,
            unanswered: 2,
            ..Recovery::default()
        }
        .words();
        assert!(
            words.ends_with(
                "; pending requests left out: 1 whose bytes could not be used, 2 too large for \
                 one event, 3 over the limit of 64 requests or 4 MiB, 1 refused by the runtime \
                 and 4 not offered after an earlier one failed; 2 not confirmed as given \
                 because the runtime did not answer"
            ),
            "{words}"
        );
        assert!(!words.contains("had no pending request"), "{words}");
    }

    /// The runtime refuses or does not answer about one request; the requests after it are not
    /// offered and are counted under their own cause, so each of the three counts holds only what
    /// its words say.
    #[test]
    fn a_hand_over_that_stops_counts_the_request_it_stopped_at_apart_from_those_after_it() {
        let counts =
            |recovery: &Recovery| (recovery.refused, recovery.unanswered, recovery.not_offered);
        let mut refused = Recovery::default();
        refused.stop(Stop::Refused, 3);
        assert_eq!(
            counts(&refused),
            (1, 0, 3),
            "one request refused, and the three after it not offered"
        );
        let mut unanswered = Recovery::default();
        unanswered.stop(Stop::Unanswered, 2);
        assert_eq!(
            counts(&unanswered),
            (0, 1, 2),
            "one request not answered about, and the two after it not offered"
        );
        let mut last = Recovery::default();
        last.stop(Stop::Refused, 0);
        assert_eq!(
            counts(&last),
            (1, 0, 0),
            "the last request refused leaves none not offered"
        );
    }

    #[test]
    fn the_requests_left_out_are_one_sentence_with_a_count_for_each_cause_that_has_one() {
        let words_of = |unavailable, oversized, over_cap, refused, not_offered, unanswered| {
            Recovery {
                baseline: true,
                unavailable,
                oversized,
                over_cap,
                refused,
                not_offered,
                unanswered,
                ..Recovery::default()
            }
            .words()
        };
        let after = "started again after the plugin runtime was lost, with no state or history from \
                     before the loss; ";
        assert_eq!(
            words_of(1, 0, 0, 0, 0, 0),
            format!("{after}pending requests left out: 1 whose bytes could not be used")
        );
        assert_eq!(
            words_of(0, 4, 0, 2, 0, 0),
            format!(
                "{after}pending requests left out: 4 too large for one event and 2 refused by the \
                 runtime"
            )
        );
        assert_eq!(
            words_of(0, 0, 0, 0, 0, 3),
            format!("{after}3 not confirmed as given because the runtime did not answer")
        );
        assert_eq!(
            words_of(0, 0, 0, 1, 5, 0),
            format!(
                "{after}pending requests left out: 1 refused by the runtime and 5 not offered \
                 after an earlier one failed"
            )
        );
        assert_eq!(
            words_of(0, 0, 0, 0, 2, 1),
            format!(
                "{after}pending requests left out: 2 not offered after an earlier one failed; 1 \
                 not confirmed as given because the runtime did not answer"
            )
        );
    }

    #[test]
    fn the_decode_counts_are_told_apart_from_the_requests_given() {
        let words = Recovery {
            decode_queued: 8,
            decode_full: 1,
            ..Recovery::default()
        }
        .words();
        assert!(
            words.ends_with(
                "8 pending requests were queued to be decoded again; 1 pending request could not \
                 be queued to be decoded again because the decode queue was full"
            ),
            "{words}"
        );
    }

    fn event(bytes: usize) -> ScopedSourceEvent {
        ScopedSourceEvent::new(
            SourceEventHandle::new("src-1").expect("a handle"),
            SourceProvenance::NativeProtocol,
            1,
            Some("1".to_owned()),
            vec![0_u8; bytes],
        )
    }

    fn id(byte: u8) -> PendingResourceId {
        PendingResourceId::new(kr_protocol::scalars::Uuid::from_bytes([byte; 16]))
    }

    /// A request of another package, or one whose frame is gone, that comes after the sixty-fourth
    /// request that could be given is not counted as past the limit; one that could be given is.
    #[test]
    fn the_bounds_count_only_requests_that_could_have_been_given() {
        let generation = SourceGeneration::new(1);
        let mut fill = Fill::default();
        for byte in 0..64 {
            fill.add(id(byte), generation, false, Read::Given(event(10), true));
        }
        fill.add(id(100), generation, false, Read::OtherPackage);
        fill.add(id(101), generation, false, Read::Unavailable);
        fill.add(id(102), generation, false, Read::Given(event(10), true));
        assert_eq!(fill.offers.len(), 64);
        assert_eq!(
            fill.unavailable, 1,
            "a missing frame is counted as missing and not as past the limit"
        );
        assert_eq!(
            fill.over_cap, 1,
            "another package's request is not counted, and the one that could be given is"
        );
        let words = Recovery {
            baseline: true,
            given: 64,
            approvals: 64,
            unavailable: fill.unavailable,
            over_cap: fill.over_cap,
            ..Recovery::default()
        }
        .words();
        assert!(
            words.contains(
                "pending requests left out: 1 whose bytes could not be used and 1 over the limit \
                 of 64 requests or 4 MiB"
            ),
            "{words}"
        );

        // A request too large for one event takes no place: four of them, a request that could be
        // given after them, and the sixty-four places and the 4 MiB are still free.
        let mut fill = Fill::default();
        let too_large = usize::try_from(kr_plugin_service::client::MAX_OFFERED_EVENT_BYTES)
            .expect("the bound is a size");
        for byte in 0..4 {
            fill.add(
                id(byte),
                generation,
                false,
                Read::Given(event(too_large), false),
            );
        }
        for byte in 10..74 {
            fill.add(id(byte), generation, false, Read::Given(event(10), true));
        }
        assert_eq!(
            fill.oversized, 4,
            "a request too large for one event is counted as that"
        );
        assert_eq!(
            (fill.offers.len(), fill.over_cap),
            (64, 0),
            "a request that cannot be given in one event took a place or bytes from those that can"
        );

        // The bound on bytes: four requests of a million bytes fit, a fifth does not.
        let mut fill = Fill::default();
        for byte in 0..5 {
            fill.add(
                id(byte),
                generation,
                false,
                Read::Given(event(1_000_000), false),
            );
        }
        assert_eq!(
            (fill.oversized, fill.offers.len(), fill.over_cap),
            (0, 4, 1)
        );
    }

    #[test]
    fn the_longest_form_of_a_restart_says_every_clause() {
        let words = Recovery::with_every_clause().words();
        let widest = u64::MAX;
        let away = format!(
            "while the runtime was away the worker passed over {widest} upstream frames \
             ({widest} bytes) and {widest} terminal spans ({widest} bytes), which the component \
             was never given, and dropped {widest} observations ({widest} bytes) because its \
             queue was full"
        );
        for clause in [
            "the worker gave it 64 pending requests from its own records, oldest first, 64 of them \
             already read as approvals",
            "pending requests left out: 99999 whose bytes could not be used, 99999 too large for \
             one event, 99999 over the limit of 64 requests or 4 MiB, 64 refused by the runtime and \
             64 not offered after an earlier one failed; 64 not confirmed as given because the \
             runtime did not answer",
            away.as_str(),
            "8 pending requests were queued to be decoded again",
            "56 pending requests could not be queued to be decoded again because the decode queue \
             was full",
        ] {
            assert!(words.contains(clause), "{clause}: {words}");
        }
    }
}
