//! What a gateway connection's stream says about the terminal's conversation and turn, and what the
//! broker does about it.
//!
//! The terminal behind a gateway starts, resumes, forks and leaves conversations, and the server
//! it speaks to answers or announces each in its own protocol. A connector's table says which
//! messages those are and where in them the thread and the turn are named (see
//! [`Reading`](crate::broker::reading::Reading)); this module reads them and keeps the instance's
//! binding true to them. Thread identity never comes from matching prompt text and timestamps.
//!
//! # What holds rich mutations back
//!
//! Rich mutations are suspended, with a reason of their own, for as long as the broker cannot say
//! which conversation the terminal is in:
//!
//! * a request of the terminal's that selects or leaves a conversation is in flight, since a
//!   mutation admitted meanwhile would reach the conversation being left;
//! * the outcome of such a request is unknown (its reply was unreadable, it was given up at the
//!   deadline or its connection ended, or its bytes went in part), or the conversation it selected
//!   belongs to another live execution;
//! * no reply has named a conversation yet ([`THREAD_NOT_READ`], set at launch).
//!
//! Replies can come in any order, so what a success reply names is not applied when it arrives. It
//! is kept until no request that selects or leaves a conversation is in flight, and the replies
//! are then applied in the order their requests were admitted: the last selection decides the
//! conversation, a leave ends the conversation it names when that is the one bound by then, and an
//! older reply never restores a conversation a later request has left. A request whose reply
//! never came leaves the instance suspended until a later selection has named the conversation.
//! A notification that closes a conversation, or reports a turn in one the terminal is not bound
//! to, arrives in the server's order, which a reply kept this way no longer has: where it names
//! the conversation such a reply selected, that reply is not applied and the instance waits for
//! the next selection that is answered.
//!
//! # Requests that select nothing
//!
//! A terminal also starts threads of its own that it never shows: the one a terminal asks the
//! server for to title the conversation is started, given a turn and left while the conversation's
//! own turn runs. The table says by conditions on the request, read here when the request is
//! admitted, which requests of a selecting method those are. A hidden request is one whose message
//! holds, at every condition's place, one of the condition's values, each of the same type and
//! equal; a request whose place is absent or holds a value of another type, and a method whose
//! route states no condition, are not hidden. A hidden request is not kept open, so nothing waits
//! for it: its reply selects nothing, clears no hold and drops no turn, the thread it started is
//! never the binding, a turn in that thread is not the conversation's turn and its end is no
//! completion of the conversation's, and a leave of that thread changes nothing.
//!
//! A request of a route that states conditions, whose message the conditions cannot be read in (the
//! parameters are not an object: a server may take a positional array, which names no member), is
//! neither hidden nor a selection. Its reply is never applied as a selection, and from its
//! admission what the terminal is in is unknown, as for a selection whose outcome is lost: rich
//! mutations wait until a selection that the terminal asks for after it is adopted. Only the
//! server's refusal, or the knowledge that the frame never went, says that no thread was started,
//! and then the binding is as it was; a success reply, a reply that cannot be read and a lost
//! outcome keep it unknown. A notification of such a method, which has no reply, changes nothing.
//! A member repeated inside the parameters takes its last occurrence here and in the server alike.
//!
//! A leave names the conversation it ends. One that names a conversation other than the bound one
//! is not kept open either, unless a request that selects is open or the reply to one is kept: that
//! reply may be the conversation named. This holds for every table, one that states no condition
//! included: such a table reads its selections as it always did, and its leaves of another
//! conversation hold nothing back. A leave of the bound conversation leaves the instance with
//! none, and no earlier selection is restored: the instance waits for the next reply that names a
//! conversation.
//!
//! What stays unknown to this reader: a switch the terminal makes from its own cache sends no
//! frame; the terminal's view of a sub-agent's thread sends none either; an approval is not
//! attributed to a thread; and a turn that is already running when a thread is selected is not
//! recovered from the selecting reply.
//!
//! A permit admitted before any of this happened is checked again when it is taken: see
//! [`Broker::take_mutation`](crate::broker::Broker::take_mutation).

use std::collections::{BTreeMap, VecDeque};

use kr_protocol::broker::{
    InstanceCapabilityIdentity, InstanceCapabilityRecord, InstanceCapabilityState,
    InstanceEvidenceSource, InstanceInvalidation,
};
use kr_protocol::gateway::RichOperation;
use kr_protocol::ids::{
    AgentThreadId, AgentTurnId, ApplicationInstanceId, CapabilityId, CapabilityRevision,
    GatewayConnectionId, PendingResourceId, UpstreamMethod, UpstreamRequestId,
};
use kr_protocol::scalars::{Nullable, TimestampMs};

use crate::broker::connectors::DECISION_SCHEMA;
use crate::broker::error::{BrokerError, Result};
use crate::broker::gateway::{identifier_of, member_at};
use crate::broker::ledger::TransitionCause;
use crate::broker::observation::PrivacyMark;
use crate::broker::reading::{RequestReading, WordsRoute};
use crate::broker::semantic::HistoryKind;
use crate::broker::{
    Broker, BrokerState, CONVERSATION_NOT_BOUND, OnStoreFault, PackageIdentity, THREAD_NOT_READ,
};
use kr_protocol::gateway::DownstreamRequestId;

/// Why rich mutations wait while a request of the terminal's that selects or leaves a conversation
/// has not been answered.
const SELECTION_IN_FLIGHT: &str = "the terminal has asked to change its conversation and the \
                                   server has not answered, so which conversation it is in is \
                                   unknown";

/// Why rich mutations wait after such a request ended in a way that does not say what became of
/// it.
const SELECTION_UNKNOWN: &str = "what became of the terminal's last request to change its \
                                 conversation is unknown, so which conversation it is in is \
                                 unknown";

/// How many turns an instance keeps the first mark of privacy mode for: the newest 64 turns of its
/// binding. The record is a bound on memory. When a turn is recorded for the first time and 64 are
/// kept, the OLDEST record falls out: a 65th turn leaves the first one unrecorded, and a start of
/// that first turn after it is a first start again, which takes the mark of that moment.
pub(super) const TURN_MARKS_KEPT: usize = 64;

/// Where privacy mode stood at the first start of each of an instance's newest turns: the mark
/// that the words of a turn are held to.
///
/// A turn's mark is taken where its start is first seen on the stream and is never replaced. Every
/// later start of the turn takes the recorded mark, whatever stood between: a repeat right after
/// it, the turn's end, or the start of another turn. Where the turn is not recorded (it never
/// started on this stream, or its record fell out) it has no mark and its words are not kept.
///
/// The record holds [`TURN_MARKS_KEPT`] turns. It ends where the binding ends, in
/// `BrokerState::advance_binding`, where the instance's conversation changes or goes (the turn
/// that ran is then dropped), and it goes with the instance when the instance ends. A turn's end
/// does not clear it, and neither does the report of a turn's end from another source
/// (`Broker::set_turn`): a start of the turn that follows is held to the first mark.
#[derive(Debug, Default)]
pub(super) struct TurnMarks(VecDeque<(AgentTurnId, PrivacyMark)>);

impl TurnMarks {
    /// Returns the mark taken at the first start of `turn`, where it is recorded.
    pub(super) fn of(&self, turn: &AgentTurnId) -> Option<PrivacyMark> {
        self.0
            .iter()
            .find(|(held, _)| held == turn)
            .map(|(_, mark)| *mark)
    }

    /// Records `now` as the mark of `turn`'s first start, unless the turn is recorded already: the
    /// mark that stands is never replaced. The oldest record falls out where the record is full.
    pub(super) fn first_start(&mut self, turn: &AgentTurnId, now: PrivacyMark) {
        if self.of(turn).is_some() {
            return;
        }
        if self.0.len() >= TURN_MARKS_KEPT {
            self.0.pop_front();
        }
        self.0.push_back((turn.clone(), now));
    }

    /// Forgets every turn: the binding the marks were taken under has ended.
    pub(super) fn clear(&mut self) {
        self.0.clear();
    }
}

impl super::Instance {
    // A restart or completion must not put the identifier of a private turn into history.
    // A turn set outside this stream has no recorded start, so use the frame's own mark.
    fn note_turn(
        &mut self,
        kind: HistoryKind,
        turn: &AgentTurnId,
        now: TimestampMs,
        frame: PrivacyMark,
    ) {
        let admitted = self.turn_marks.of(turn).unwrap_or(frame);
        let _ = self.semantic.append_reported(
            kind,
            turn.as_str(),
            now,
            self.observed_under(),
            admitted,
        );
    }
}

/// What a request of the terminal's that is still open is, as far as the broker's reading goes.
#[derive(Clone, Debug)]
enum OpenKind {
    /// A request whose success reply names the conversation the terminal selected, and where.
    Selection(kr_plugin_sdk::connector::FieldPath),
    /// A request that leaves the conversation it names.
    Leave(Option<String>),
    /// A request the connector's table does not classify, whose effect is unknown.
    Unlisted,
    /// A request of a selecting method whose message the table's conditions cannot be read in: it
    /// may have started a thread that no reading of it can name.
    Unreadable,
}

/// One request of the terminal's forwarded to the server and not yet answered or given up.
#[derive(Clone, Debug)]
struct OpenRequest {
    seq: u64,
    privacy: PrivacyMark,
    kind: OpenKind,
}

/// What a success reply to a request that selects or leaves a conversation did to the terminal's.
#[derive(Clone, Debug)]
enum Effect {
    /// The terminal is in this conversation. `clean` says that when the reply came, every request
    /// of an unlisted method admitted before the request had been answered, so the reply is one a
    /// suspension an unlisted frame caused may lift on.
    Select {
        thread: AgentThreadId,
        clean: bool,
        privacy: PrivacyMark,
    },
    /// The terminal left this conversation, where the request named one.
    Leave {
        left: Option<String>,
        privacy: PrivacyMark,
    },
}

/// Why the instance stays suspended after a selection's outcome was lost or refused.
#[derive(Clone, Debug)]
struct Hold {
    /// The request that left it, by sequence number.
    seq: u64,
    reason: String,
}

/// What the broker keeps of one gateway-served instance's stream.
#[derive(Debug, Default)]
pub struct StreamState {
    next_seq: u64,
    /// The requests of the terminal's still open, by the identifier this host forwarded them
    /// under.
    open: BTreeMap<UpstreamRequestId, OpenRequest>,
    /// What the success replies received while another request was still in flight did, by the
    /// sequence number of the request they answered.
    proven: BTreeMap<u64, Effect>,
    /// The sequence number of the last reply applied.
    adopted: u64,
    hold: Option<Hold>,
    /// The sequence number of the last frame of an unlisted method, which suspended rich mutations
    /// for a reason of its own.
    unlisted: Option<u64>,
    /// Whether a request of an unlisted method was given up unanswered: the server may still be
    /// carrying it out, and nothing will say when it has, so no selection lifts its suspension.
    unlisted_lost: bool,
}

impl StreamState {
    /// Returns why rich mutations wait on the stream, while they do.
    #[must_use]
    pub fn reason(&self) -> Option<&str> {
        if self
            .open
            .values()
            .any(|open| matches!(open.kind, OpenKind::Selection(_) | OpenKind::Leave(_)))
        {
            return Some(SELECTION_IN_FLIGHT);
        }
        // An unreadable request waits for its reply, which says whether it started a thread. A
        // selection answered after it names the conversation the terminal is in, so it ends this.
        if self
            .open
            .values()
            .any(|open| matches!(open.kind, OpenKind::Unreadable) && open.seq > self.adopted)
        {
            return Some(SELECTION_UNKNOWN);
        }
        self.hold.as_ref().map(|hold| hold.reason.as_str())
    }

    /// Returns true while a request that selects a conversation is open, or a success reply to one
    /// is kept until older requests are answered.
    fn selection_pending(&self) -> bool {
        self.open
            .values()
            .any(|open| matches!(open.kind, OpenKind::Selection(_)))
            || self
                .proven
                .values()
                .any(|effect| matches!(effect, Effect::Select { .. }))
    }

    fn take_seq(&mut self) -> u64 {
        self.next_seq = self.next_seq.saturating_add(1);
        self.next_seq
    }

    /// Notes a frame of an unlisted method.
    pub(super) fn note_unlisted(&mut self) -> u64 {
        let seq = self.take_seq();
        self.unlisted = Some(seq);
        seq
    }

    /// Forgets a request of the terminal's that will not be answered, and says whether the server
    /// may have read it.
    ///
    /// One the server may have read leaves what it did unknown: a request that selects or leaves a
    /// conversation holds the instance back until a later reply names the conversation, and one of
    /// an unlisted method keeps its suspension until a new connection opens.
    pub(super) fn give_up(&mut self, id: &UpstreamRequestId, unknown: bool) {
        if let Some(open) = self.open.remove(id)
            && unknown
        {
            match open.kind {
                OpenKind::Selection(_) | OpenKind::Leave(_) | OpenKind::Unreadable => {
                    self.hold_unknown(open.seq);
                }
                OpenKind::Unlisted => self.unlisted_lost = true,
            }
        }
    }

    /// Forgets what an earlier connection left unsaid about requests of unlisted methods: the
    /// server that was carrying them out went with that connection.
    #[cfg(any(unix, test, feature = "testing"))]
    pub(super) fn new_connection(&mut self) {
        self.unlisted_lost = false;
    }

    /// Holds the instance back, because what became of request `seq` is unknown, unless a later
    /// reply has already been adopted.
    fn hold_unknown(&mut self, seq: u64) {
        if seq <= self.adopted {
            return;
        }
        let later = self.hold.as_ref().is_some_and(|hold| hold.seq > seq);
        if !later {
            self.hold = Some(Hold {
                seq,
                reason: SELECTION_UNKNOWN.to_owned(),
            });
        }
    }
}

/// Reads a thread or a turn named in a message, where the message names one as text.
fn named(value: &serde_json::Value, path: &kr_plugin_sdk::connector::FieldPath) -> Option<String> {
    member_at(value, path)
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
}

impl BrokerState {
    /// Notes a request of the terminal's that has just been admitted, and returns the identifier
    /// it stays open under when it is one whose reply or end matters.
    ///
    /// A request that selects or leaves a conversation takes the next sequence number as the one
    /// whose reply may be adopted, and a request the table does not classify is noted so that the
    /// suspension it caused lifts only when a later selection has named the conversation and every
    /// such request before it has been answered. A hidden request, and a leave of a conversation
    /// other than the bound one while no selection is pending, are not kept: none is returned.
    pub(super) fn stream_admit(
        &mut self,
        connection: GatewayConnectionId,
        application_instance_id: ApplicationInstanceId,
        method: &UpstreamMethod,
        frame: &[u8],
        request: Option<(&UpstreamRequestId, PrivacyMark)>,
        unlisted: bool,
    ) -> Option<UpstreamRequestId> {
        let reading = self
            .gateway
            .connection(connection)
            .and_then(|held| held.reading.clone());
        let instance = self.instances.get_mut(&application_instance_id)?;
        let body = || {
            serde_json::from_slice::<serde_json::Value>(frame).unwrap_or(serde_json::Value::Null)
        };
        let kind = match reading.as_deref() {
            Some(reading) if reading.selections.contains_key(method) => {
                let places = reading.selections.get(method)?;
                // The frame is parsed only where the route states conditions. A member repeated
                // inside `params` takes its last occurrence here and in the server alike, which
                // keeps `params` as a JSON value first; one repeated at the top of the message is
                // refused before the request is admitted.
                match places.read(frame) {
                    // A request the terminal makes for a thread of its own, that it never shows,
                    // selects nothing: its reply and that thread's leave change nothing here.
                    RequestReading::Hidden => return None,
                    // A request the conditions cannot be tested against may have started a thread
                    // that no reading of it can name, so what the terminal is in is unknown while
                    // it waits for its reply, and stays unknown when the reply succeeds, cannot be
                    // read or never comes. The server's refusal, or a frame that never went, says
                    // nothing was started: the binding is as it was. Its success reply is never
                    // applied as a selection. A notification, which has no reply, changes nothing.
                    RequestReading::Unreadable => Some(OpenKind::Unreadable),
                    RequestReading::Selects => Some(OpenKind::Selection(places.thread.clone())),
                }
            }
            Some(reading) if reading.leaves.contains_key(method) => {
                let named_by = reading
                    .leaves
                    .get(method)
                    .and_then(|path| named(&body(), path));
                // A leave of a conversation other than the bound one changes nothing, unless a
                // selection is open or its reply waits: that one may be the conversation named.
                if let Some(left) = named_by.as_deref()
                    && instance
                        .thread_id
                        .as_ref()
                        .map(ToString::to_string)
                        .as_deref()
                        != Some(left)
                    && !instance.stream.selection_pending()
                {
                    return None;
                }
                Some(OpenKind::Leave(named_by))
            }
            _ => None,
        };
        match kind {
            Some(kind) => {
                let (id, privacy) = request?;
                let id = id.clone();
                let seq = instance.stream.take_seq();
                instance
                    .stream
                    .open
                    .insert(id.clone(), OpenRequest { seq, privacy, kind });
                Some(id)
            }
            None if unlisted => {
                let seq = instance.stream.note_unlisted();
                let (id, privacy) = request?;
                let id = id.clone();
                instance.stream.open.insert(
                    id.clone(),
                    OpenRequest {
                        seq,
                        privacy,
                        kind: OpenKind::Unlisted,
                    },
                );
                Some(id)
            }
            None => None,
        }
    }

    /// Applies the replies received so far, in the order their requests were admitted, once no
    /// request that selects or leaves a conversation is still in flight.
    ///
    /// The last selection among them decides the conversation, so what an older one named is not
    /// taken at all: nothing is bound that an obsolete request named, and no refusal is made for
    /// it. A leave after it ends the conversation it names when that is the one bound by then.
    fn apply_stream(&mut self, application_instance_id: ApplicationInstanceId, now: TimestampMs) {
        let Some(instance) = self.instances.get_mut(&application_instance_id) else {
            return;
        };
        let stream = &mut instance.stream;
        let in_flight = stream
            .open
            .values()
            .any(|open| matches!(open.kind, OpenKind::Selection(_) | OpenKind::Leave(_)));
        if !in_flight {
            // What a reply says about a request older than one whose outcome is unknown, or whose
            // conversation could not be bound, is moot: that request decides what the terminal is
            // in, and the next selection that is answered will say.
            let floor = stream
                .adopted
                .max(stream.hold.as_ref().map_or(0, |hold| hold.seq));
            let proven: Vec<(u64, Effect)> = std::mem::take(&mut stream.proven)
                .into_iter()
                .filter(|(seq, _)| *seq > floor)
                .collect();
            let from = proven
                .iter()
                .rposition(|(_, effect)| matches!(effect, Effect::Select { .. }))
                .unwrap_or(0);
            for (seq, effect) in proven.into_iter().skip(from) {
                match effect {
                    Effect::Select {
                        thread,
                        clean,
                        privacy,
                    } => {
                        self.adopt_thread(
                            application_instance_id,
                            seq,
                            thread,
                            clean,
                            now,
                            privacy,
                        );
                    }
                    Effect::Leave { left, privacy } => {
                        self.adopt_leave(application_instance_id, seq, left, now, privacy)
                    }
                }
            }
        }
        self.renew_gateway_evidence(application_instance_id, now);
    }

    /// Takes the conversation a reply named as the instance's binding, or holds the instance back
    /// when it cannot be taken.
    fn adopt_thread(
        &mut self,
        application_instance_id: ApplicationInstanceId,
        seq: u64,
        thread: AgentThreadId,
        clean: bool,
        now: TimestampMs,
        privacy: PrivacyMark,
    ) {
        let current = self
            .instances
            .get(&application_instance_id)
            .and_then(|instance| instance.thread_id.clone());
        let mut refusal = None;
        let mut moved = false;
        if current.as_ref() != Some(&thread) {
            match self.advance_binding_marked(
                application_instance_id,
                Some(thread.clone()),
                now,
                privacy,
            ) {
                Ok(_) => moved = true,
                Err(error) => {
                    // Another live execution owns the conversation the terminal selected. It is
                    // never published as this instance's binding: the binding becomes none, and
                    // the instance says why it waits.
                    let _ =
                        self.advance_binding_marked(application_instance_id, None, now, privacy);
                    refusal = Some(format!("{CONVERSATION_NOT_BOUND}: {error}"));
                    if let Some(instance) = self.instances.get_mut(&application_instance_id)
                        && let Some(left) = current.as_ref()
                    {
                        instance.note_thread(HistoryKind::ThreadEnded, left.as_str(), now, privacy);
                    }
                }
            }
        }
        let selected = refusal.is_none();
        let Some(instance) = self.instances.get_mut(&application_instance_id) else {
            return;
        };
        if moved {
            instance.note_thread(HistoryKind::ThreadStarted, thread.as_str(), now, privacy);
        }
        instance.stream.adopted = instance.stream.adopted.max(seq);
        // An unlisted frame's suspension lifts when a conversation was named after it by a reply
        // that came when no unlisted request before it was still unanswered or lost.
        if selected
            && clean
            && let Some(unlisted) = instance.stream.unlisted
            && unlisted < seq
        {
            instance.rich_suspension = None;
            instance.stream.unlisted = None;
        }
        instance.thread_unread = (!selected).then_some(THREAD_NOT_READ);
        instance.stream.hold = match refusal {
            Some(reason) => Some(Hold { seq, reason }),
            None => instance.stream.hold.take().filter(|hold| hold.seq > seq),
        };
    }

    /// Ends the bound conversation when the terminal left it, or says what is not known about a
    /// leave that names none.
    fn adopt_leave(
        &mut self,
        application_instance_id: ApplicationInstanceId,
        seq: u64,
        left: Option<String>,
        now: TimestampMs,
        privacy: PrivacyMark,
    ) {
        let Some(instance) = self.instances.get(&application_instance_id) else {
            return;
        };
        let bound = instance.thread_id.as_ref().map(ToString::to_string);
        match left {
            Some(left) if bound.as_deref() == Some(left.as_str()) => {
                let _ = self.advance_binding_marked(application_instance_id, None, now, privacy);
                let Some(instance) = self.instances.get_mut(&application_instance_id) else {
                    return;
                };
                instance.note_thread(HistoryKind::ThreadEnded, &left, now, privacy);
                // The conversation is left, and an unknown request before it is not made known by
                // that: only a selection that is answered ends a hold.
                instance.stream.adopted = instance.stream.adopted.max(seq);
                instance.thread_unread = Some(THREAD_NOT_READ);
            }
            // A conversation other than the bound one was left: the binding stands.
            Some(_) => {}
            // A leave that names no conversation leaves which one the terminal is in unknown.
            None => {
                if let Some(instance) = self.instances.get_mut(&application_instance_id) {
                    instance.stream.hold_unknown(seq);
                }
            }
        }
    }

    /// Applies the reply to one request of the terminal's that was open.
    fn stream_replied(
        &mut self,
        application_instance_id: ApplicationInstanceId,
        open: &OpenRequest,
        succeeded: bool,
        refused: bool,
        body: &serde_json::Value,
        now: TimestampMs,
    ) {
        let Some(instance) = self.instances.get_mut(&application_instance_id) else {
            return;
        };
        let stream = &mut instance.stream;
        // A reply older than one already applied changes nothing: it never restores a conversation
        // the terminal has left. An error reply is a refusal the server proved, and the terminal
        // changes its conversation only on a success reply that names it, so nothing changed.
        if matches!(open.kind, OpenKind::Unreadable) {
            // Only a refusal says no thread was started. A success, which this host cannot read a
            // thread out of, and a reply that is neither leave what the terminal is in unknown,
            // unless a selection answered after the request has named it.
            if !refused {
                stream.hold_unknown(open.seq);
            }
        } else if succeeded && open.seq > stream.adopted {
            match &open.kind {
                OpenKind::Selection(path) => {
                    match named(body, path).and_then(|thread| AgentThreadId::new(thread).ok()) {
                        Some(thread) => {
                            let clean = !stream.unlisted_lost
                                && !stream.open.values().any(|other| {
                                    matches!(other.kind, OpenKind::Unlisted) && other.seq < open.seq
                                });
                            stream.proven.insert(
                                open.seq,
                                Effect::Select {
                                    thread,
                                    clean,
                                    privacy: open.privacy,
                                },
                            );
                        }
                        None => stream.hold_unknown(open.seq),
                    }
                }
                OpenKind::Leave(left) => {
                    stream.proven.insert(
                        open.seq,
                        Effect::Leave {
                            left: left.clone(),
                            privacy: open.privacy,
                        },
                    );
                }
                OpenKind::Unlisted | OpenKind::Unreadable => {}
            }
        }
        self.apply_stream(application_instance_id, now);
    }

    /// Forgets a request of the terminal's that will not be answered, and applies what that lets
    /// go of.
    pub(super) fn stream_given_up(
        &mut self,
        application_instance_id: ApplicationInstanceId,
        id: &UpstreamRequestId,
        unknown: bool,
        now: TimestampMs,
    ) {
        let Some(instance) = self.instances.get_mut(&application_instance_id) else {
            return;
        };
        instance.stream.give_up(id, unknown);
        self.apply_stream(application_instance_id, now);
    }

    /// Returns the route of an instance's agent's own words and the package that declares it, where
    /// the instance is QUALIFIED to have them: the one test that the mark of service and the
    /// decoder both stand on.
    ///
    /// Two things hold together. The connection's pinned reading has the table's member that names
    /// the route; and a binding of exactly the connection's package is live on the instance, not
    /// ending and not revoked under a policy that disables it. A table alone says what a package
    /// claims, and a package that is not bound, or is on its way out, or whose release stands
    /// revoked under such a policy, has no standing to say where the agent's words are (under the
    /// policy that only warns, a revoked release keeps its standing). The revocation is read from
    /// a term of its own: a component's fault, before or after it, neither gives a revoked release
    /// its standing back nor takes it from one that has it. The words come from the connector's
    /// table, not from the component.
    pub(super) fn words_route_of(
        &self,
        application_instance_id: ApplicationInstanceId,
    ) -> Option<(WordsRoute, PackageIdentity)> {
        let connection = self.gateway.native_connection_of(application_instance_id)?;
        let route = connection.reading.as_ref()?.agent_message.clone()?;
        let package = self
            .connection_packages
            .get(&connection.connection)?
            .clone();
        self.bindings
            .values()
            .any(|binding| {
                binding.application_instance_id == application_instance_id
                    && binding.package() == package
                    && !binding.ending
                    && !binding.revoked
            })
            .then_some((route, package))
    }

    /// Moves the newest moment at which the session was served the agent's own words forward to
    /// `at`. It never moves back.
    pub(super) fn mark_words_served(&mut self, at: TimestampMs) {
        self.words_served_at = self.words_served_at.max(Some(at));
    }

    /// Moves the mark forward to `at` where the instance is qualified to have the words now.
    ///
    /// This is how the mark moves where the instance must be qualified now: where service is
    /// proven (the evidence is renewed) and, before the change itself, wherever the standing ends
    /// (the connection closes, a binding ends or is revoked). Two callers move it
    /// without the test: the write of a line, which has just proven service at the line's own
    /// time, and the end of an instance, which has read the test before it removes the instance.
    /// The mark then is the last moment the instance was served, and not an earlier one that a
    /// later loss of standing left behind.
    pub(super) fn mark_words_served_where_qualified(
        &mut self,
        application_instance_id: ApplicationInstanceId,
        at: TimestampMs,
    ) {
        if self.instances.contains_key(&application_instance_id)
            && self.words_route_of(application_instance_id).is_some()
        {
            self.mark_words_served(at);
        }
    }

    /// Records what the capability map says about a gateway-served instance: what the connection's
    /// tables let a client do, and whether the package may answer an approval.
    ///
    /// The evidence is the connection's own (`LiveBinding`), the vocabulary a channel's is written
    /// in. Evidence about the thread the binding names is invalidated by every change of binding,
    /// so this runs again after each, and when the binding's grants change.
    pub(super) fn renew_gateway_evidence(
        &mut self,
        application_instance_id: ApplicationInstanceId,
        now: TimestampMs,
    ) {
        let Some(connection) = self.gateway.native_connection_of(application_instance_id) else {
            return;
        };
        // A connection whose table says nothing the core reads or answers says nothing about what
        // a client can do here: its evidence is whatever else recorded it.
        let Some(reading) = connection
            .reading
            .clone()
            .filter(|reading| reading.reads_the_stream() || reading.answers.is_some())
        else {
            return;
        };
        let rich = connection.rich.clone();
        let connection_id = connection.connection;
        let Some(package) = self.connection_packages.get(&connection_id).cloned() else {
            return;
        };
        // The mark of service stands on its own test: the capability evidence below goes on with
        // no binding for what it records, and the agent's words must not.
        self.mark_words_served_where_qualified(application_instance_id, now);
        let Some(instance) = self.instances.get(&application_instance_id) else {
            return;
        };
        let mut identity = InstanceCapabilityIdentity {
            profile_id: Nullable::from(instance.profile_id.clone()),
            binary_digest: Nullable::from(
                instance
                    .process
                    .as_ref()
                    .map(|launched| launched.handle.executable_digest),
            ),
            ..InstanceCapabilityIdentity::default()
        };
        let binding = self.bindings.values().find(|binding| {
            binding.application_instance_id == application_instance_id
                && binding.package() == package
        });
        identity.plugin_id = Nullable::some(package.plugin_id.clone());
        identity.package_digest = Nullable::some(package.package_digest);
        identity.publisher_id = Nullable::some(package.publisher_id.clone());
        identity.binding_id = Nullable::from(binding.map(|binding| binding.binding_id));
        identity.binding_revision = Nullable::some(instance.binding_revision);
        let operation = |operation: RichOperation, what: &str| {
            rich.for_operation(operation)
                .map(|_| ())
                .map_err(|_| format!("this connector's table declares no way to {what}"))
        };
        let answers = match (&reading, binding) {
            (reading, Some(binding)) => reading.answers.as_ref().map_or_else(
                || Err("this connector's table answers no approval".to_owned()),
                |answers| {
                    if answers
                        .methods
                        .iter()
                        .any(|method| binding.may_encode(method))
                    {
                        Ok(())
                    } else {
                        Err(
                            "this package is not trusted to answer the approvals its table \
                             names"
                                .to_owned(),
                        )
                    }
                },
            ),
            _ => Err("this connector's table answers no approval".to_owned()),
        };
        let wanted = [
            (
                "agent.prompt",
                operation(RichOperation::PromptSubmit, "submit a prompt"),
            ),
            (
                "agent.prompt.queue",
                operation(RichOperation::PromptQueue, "queue a prompt"),
            ),
            (
                "agent.steer",
                operation(RichOperation::TurnSteer, "steer a turn"),
            ),
            (
                "agent.cancel",
                operation(RichOperation::TurnCancel, "cancel a turn"),
            ),
            ("agent.approval", answers),
        ];
        for (name, outcome) in wanted {
            let Ok(capability_id) = CapabilityId::new(name) else {
                continue;
            };
            let held = self
                .capabilities
                .map(application_instance_id)
                .record(&capability_id)
                .cloned();
            let (state, reason) = match outcome {
                Ok(()) => (InstanceCapabilityState::QualifiedAvailable, None),
                Err(reason) => (InstanceCapabilityState::Incompatible, Some(reason)),
            };
            // Only a change is recorded, as the next revision of the capability's record, so a
            // stream of selections does not move a revision a client read for nothing.
            if held.as_ref().is_some_and(|record| {
                record.state == state
                    && record.source == InstanceEvidenceSource::LiveBinding
                    && record.identity == identity
                    && record.disabled_reason.as_ref() == reason.as_ref()
            }) {
                continue;
            }
            let revision = held.map_or(0, |record| record.revision.get());
            let _ = self.capabilities.record(InstanceCapabilityRecord {
                capability_id,
                capability_version: "1".to_owned(),
                application_instance_id,
                identity: identity.clone(),
                revision: CapabilityRevision::new(revision.saturating_add(1)),
                state,
                source: InstanceEvidenceSource::LiveBinding,
                invalidated_by: [
                    InstanceInvalidation::BinaryChanged,
                    InstanceInvalidation::BindingChanged,
                ]
                .into_iter()
                .collect(),
                disabled_reason: Nullable::from(reason),
                observed_at: now,
            });
        }
    }

    /// Records again what every gateway connection's evidence says, after a change of which
    /// bindings there are, what each may do, or whether its rich capabilities are disabled.
    pub(super) fn renew_every_gateway_evidence(&mut self, now: TimestampMs) {
        let instances: Vec<ApplicationInstanceId> = self.instances.keys().copied().collect();
        for application_instance_id in instances {
            self.renew_gateway_evidence(application_instance_id, now);
        }
    }

    /// Withdraws what a gateway connection's evidence said, because the connection ended.
    pub(super) fn withdraw_gateway_evidence(
        &mut self,
        application_instance_id: ApplicationInstanceId,
        now: TimestampMs,
    ) {
        let map = self.capabilities.map(application_instance_id);
        let records: Vec<InstanceCapabilityRecord> = map
            .usable()
            .filter(|record| {
                record.source == InstanceEvidenceSource::LiveBinding
                    && record.identity.plugin_id.is_present()
            })
            .cloned()
            .collect();
        for record in records {
            let _ = self.capabilities.record(InstanceCapabilityRecord {
                revision: CapabilityRevision::new(record.revision.get().saturating_add(1)),
                state: InstanceCapabilityState::TemporarilyUnavailable,
                disabled_reason: Nullable::some(
                    "the gateway connection that established this has ended".to_owned(),
                ),
                observed_at: now,
                ..record
            });
        }
    }
}

impl Broker {
    /// Applies the reply to one request of the terminal's, which the server answered.
    ///
    /// A reply to a request that selects or leaves a conversation is read by what the connector's
    /// table says it names. It is adopted only when it answers the selecting request admitted
    /// last; see the module's account of what holds rich mutations back.
    pub(super) fn client_replied(
        &self,
        connection: GatewayConnectionId,
        upstream_request_id: &UpstreamRequestId,
        frame: &[u8],
        now: TimestampMs,
        privacy: PrivacyMark,
    ) {
        let mut state = self.state();
        let Some(application_instance_id) = state.gateway.instance_of(connection) else {
            return;
        };
        let Some(mut open) = state
            .instances
            .get_mut(&application_instance_id)
            .and_then(|instance| instance.stream.open.remove(upstream_request_id))
        else {
            return;
        };
        let (succeeded, refused, body) = state.gateway.connection(connection).map_or_else(
            || (false, false, serde_json::Value::Null),
            |held| {
                let body: serde_json::Value =
                    serde_json::from_slice(frame).unwrap_or(serde_json::Value::Null);
                let succeeded = body
                    .as_object()
                    .is_some_and(|members| members.contains_key(&held.table.result_field));
                // A refusal is a reply that names an error and no result.
                let refused = !succeeded
                    && body
                        .as_object()
                        .is_some_and(|members| members.contains_key(&held.table.error_field));
                (succeeded, refused, body)
            },
        );
        // The reply can wait for an earlier request. Retain the privacy
        // decision for both frames, regardless of when the binding moves.
        open.privacy = privacy.with_source(open.privacy);
        state.stream_replied(
            application_instance_id,
            &open,
            succeeded,
            refused,
            &body,
            now,
        );
    }

    /// Records that a request of the terminal's will not be answered: it was given up at its
    /// deadline, its connection ended, or its bytes never went or went in part.
    ///
    /// `unknown` says whether the server may have read it. A request that selects or leaves a
    /// conversation and may have been read leaves the instance suspended until a later reply names
    /// the conversation; one the server never saw leaves nothing behind.
    pub fn client_request_given_up(
        &self,
        connection: GatewayConnectionId,
        upstream_request_id: &UpstreamRequestId,
        unknown: bool,
    ) {
        let mut state = self.state();
        let Some(application_instance_id) = state.gateway.instance_of(connection) else {
            return;
        };
        state.stream_given_up(
            application_instance_id,
            upstream_request_id,
            unknown,
            kr_ipc::now_ms(),
        );
    }

    /// Reads what one frame the server sent says about the terminal's conversation and turn, after
    /// the frame was recorded and forwarded.
    ///
    /// A notification that a turn started or ended in the bound conversation names the running
    /// turn; one that ends the bound conversation leaves the instance with none; and one that says
    /// a request was answered or cleared settles a pending resource nobody answered. A frame about
    /// another conversation changes nothing, except where a success reply that named that
    /// conversation is still waiting for older requests to be answered: what the terminal is in
    /// then depends on an order the notification is part of, so it is left unknown.
    pub fn read_upstream_frame(
        &self,
        connection: GatewayConnectionId,
        method: &UpstreamMethod,
        frame: &[u8],
        now: TimestampMs,
    ) {
        self.read_marked_upstream_frame(
            connection,
            method,
            frame,
            now,
            self.observation.privacy_mark(),
        );
    }

    /// The duplex reader saw the first bytes before it forwarded the frame.
    pub(super) fn read_marked_upstream_frame(
        &self,
        connection: GatewayConnectionId,
        method: &UpstreamMethod,
        frame: &[u8],
        now: TimestampMs,
        privacy: PrivacyMark,
    ) {
        let mut state = self.state();
        let Some(reading) = state
            .gateway
            .connection(connection)
            .and_then(|held| held.reading.clone())
        else {
            return;
        };
        // Most of what a server says is not about the conversation, and is not parsed here.
        if !reading.reads_notification(method) {
            return;
        }
        let Some(application_instance_id) = state.gateway.instance_of(connection) else {
            return;
        };
        let Ok(body) = serde_json::from_slice::<serde_json::Value>(frame) else {
            return;
        };
        let bound = state
            .instances
            .get(&application_instance_id)
            .and_then(|instance| instance.thread_id.as_ref().map(ToString::to_string));
        // A clone shares the clock and reads no counter: the instance below borrows the state.
        let clock = state.order_clock.clone();
        // The conversations this notification names that the terminal is not bound to, and the one
        // it ends.
        let mut mentioned: Vec<String> = Vec::new();
        for (places, started) in [(&reading.turn_started, true), (&reading.turn_ended, false)] {
            let Some(places) = places.as_ref().filter(|places| &places.method == method) else {
                continue;
            };
            let (Some(thread), Some(turn)) =
                (named(&body, &places.thread), named(&body, &places.turn))
            else {
                continue;
            };
            if bound.as_deref() != Some(thread.as_str()) {
                mentioned.push(thread);
                continue;
            }
            let Ok(turn) = AgentTurnId::new(turn) else {
                continue;
            };
            let Some(instance) = state.instances.get_mut(&application_instance_id) else {
                continue;
            };
            if started {
                // A start that names the turn already running, under the mark taken where that
                // turn began, changes neither the mark nor the history. Every other start of a
                // turn that is recorded takes the recorded mark, whatever stood between (the
                // turn's end, another turn's start): the turn's words are held to where privacy
                // mode stood at its first start, never at a later one.
                if instance.turn_id.as_ref() == Some(&turn)
                    && instance.turn_marks.of(&turn).is_some()
                {
                    continue;
                }
                instance.turn_marks.first_start(&turn, privacy);
                instance.turn_id = Some(turn.clone());
                instance.note_turn(HistoryKind::TurnStarted, &turn, now, privacy);
                state.component_changes.notify_one();
                state.application_changed();
            } else if instance.turn_id.as_ref() == Some(&turn) {
                // Read first, before the entry and the notice name the turn.
                let stamp = clock.as_ref().map(crate::production::OrderClock::stamp);
                // Recorded while the turn is still the one running, so the entry names it.
                instance.note_turn(HistoryKind::TurnEnded, &turn, now, privacy);
                // The turn's result is waiting to be reviewed. A turn dropped with its binding
                // is not a completion and is not queued.
                if let Some(notices) = self.session_notices.get() {
                    notices.push(
                        kr_protocol::attention::SessionEventNotice::TurnCompleted {
                            turn_id: turn.clone(),
                        },
                        stamp,
                    );
                }
                instance.turn_id = None;
                state.component_changes.notify_one();
                state.application_changed();
            }
        }
        if let Some(path) = reading.leaves.get(method)
            && let Some(thread) = named(&body, path)
        {
            if bound.as_deref() == Some(thread.as_str()) {
                state.adopt_thread_left(application_instance_id, &thread, now, privacy);
            }
            mentioned.push(thread);
        }
        if !mentioned.is_empty() {
            state.stream_notified(application_instance_id, &mentioned, now);
        }
        if let Some((resolved, path)) = reading.request_resolved.as_ref()
            && resolved == method
            && let Some(identifier) = member_at(&body, path)
            && let Ok(upstream) = identifier_of(identifier, "the cleared request")
        {
            let request = DownstreamRequestId::new(connection, upstream);
            state.stream_resolved(&request, now);
        }
    }

    /// Interprets one request a gateway connection forwarded from the terminal's server, from the
    /// connector table's own decision response, where the instance holds a binding of that package
    /// trusted to decode it.
    ///
    /// The projection is the table's: schema [`DECISION_SCHEMA`], the decisions the table maps in
    /// its order, labelled as the package's answer action labels them, and no summary (a view shows
    /// the source frame). It goes through the broker's own checks for an interpretation. Returns
    /// `None` where no binding may decode it: the resource then stays recorded, visible and
    /// unanswerable here, and the terminal answers it.
    ///
    /// # Errors
    ///
    /// Returns [`BrokerError::UnknownSubject`] for a resource this broker does not hold,
    /// [`BrokerError::InvalidArgument`] for one a connection that reads no decision response
    /// forwarded, and whatever the interpretation refuses.
    pub fn interpret_native(
        &self,
        resource_id: PendingResourceId,
        now: TimestampMs,
    ) -> Result<Option<kr_protocol::gateway::PendingResource>> {
        let mut state = self.state();
        let (binding_id, projection) = {
            let pending = state
                .arbitration
                .get(resource_id)
                .ok_or_else(|| BrokerError::unknown(format!("no pending resource {resource_id}")))?
                .resource
                .clone();
            let connection = pending.request.connection;
            let answers = state
                .gateway
                .connection(connection)
                .and_then(|held| held.reading.as_ref())
                .and_then(|reading| reading.answers.as_ref())
                .filter(|answers| answers.methods.contains(&pending.method))
                .ok_or_else(|| {
                    BrokerError::invalid(format!(
                        "{resource_id} is not a request this connection's table answers, so no \
                         table gives it a meaning"
                    ))
                })?
                .clone();
            let Some(package) = state.connection_package(connection) else {
                return Ok(None);
            };
            // A binding of exactly the package whose table the connection reads: the same
            // identifier at other bytes or from another publisher is another decoder, whose
            // meaning this table's answer would not carry.
            let Some(binding) = state.bindings.values().find(|binding| {
                binding.application_instance_id == pending.application_instance_id
                    && binding.package() == package
                    && binding.may_decode(&pending.method)
            }) else {
                return Ok(None);
            };
            (
                binding.binding_id,
                kr_protocol::broker::DecodedProjection {
                    schema_version: DECISION_SCHEMA.to_owned(),
                    summary: String::new(),
                    decisions: answers.offered,
                },
            )
        };
        state
            .interpret_in(binding_id, resource_id, projection, None, now)
            .map(Some)
    }
}

impl BrokerState {
    /// The bound conversation was ended by the server, so the instance has none.
    fn adopt_thread_left(
        &mut self,
        application_instance_id: ApplicationInstanceId,
        left: &str,
        now: TimestampMs,
        privacy: PrivacyMark,
    ) {
        if self
            .advance_binding_marked(application_instance_id, None, now, privacy)
            .is_ok()
            && let Some(instance) = self.instances.get_mut(&application_instance_id)
        {
            instance.thread_unread = Some(THREAD_NOT_READ);
            instance.note_thread(HistoryKind::ThreadEnded, left, now, privacy);
        }
        self.renew_gateway_evidence(application_instance_id, now);
    }

    /// Leaves unknown what the terminal is in, where a notification names a conversation that a
    /// success reply still waiting for an older request had named.
    ///
    /// Such a reply is applied when the requests before it are answered, and the notification
    /// came after it: a conversation closed, or a turn started or ended in one the terminal is not
    /// bound to, changes what applying the reply would mean. The reply is not applied, and the
    /// instance waits for the next selection that is answered. A turn in the conversation the
    /// terminal is bound to is read as it comes and is not named here; a leave of any is.
    fn stream_notified(
        &mut self,
        application_instance_id: ApplicationInstanceId,
        mentioned: &[String],
        now: TimestampMs,
    ) {
        let Some(instance) = self.instances.get_mut(&application_instance_id) else {
            return;
        };
        let stream = &mut instance.stream;
        for thread in mentioned {
            let waiting: Vec<u64> = stream
                .proven
                .iter()
                .filter(|(_, effect)| {
                    matches!(effect, Effect::Select { thread: held, .. } if held.as_str() == thread)
                })
                .map(|(seq, _)| *seq)
                .collect();
            for seq in waiting {
                stream.proven.remove(&seq);
                stream.hold_unknown(seq);
            }
        }
        self.apply_stream(application_instance_id, now);
    }

    /// Settles a pending resource the server says was answered or cleared.
    ///
    /// A resource nobody answered, or whose answer is reserved and has no marker, is cancelled: the
    /// server decided alone, and a rich answer waiting for its marker loses. A resource whose
    /// answer is dispatched and held by a writer is left to that writer, whose settlement says
    /// whether the answer went: the notification can arrive before the write is accounted for. One
    /// whose answer went before this process started is uncertain. One that has ended stays as it
    /// is.
    pub(super) fn stream_resolved(&mut self, request: &DownstreamRequestId, now: TimestampMs) {
        let Some(pending) = self.arbitration.by_request(request) else {
            return;
        };
        if pending.resource.state.is_terminal() {
            return;
        }
        if pending.dispatched
            && pending.transmitter != Some(crate::broker::arbitration::Transmitter::Spent)
        {
            return;
        }
        let Ok(transition) = self.arbitration.plan_upstream_resolved(request) else {
            return;
        };
        let _ = self.commit_transition(
            transition,
            now,
            TransitionCause::Upstream,
            None,
            OnStoreFault::CarryOn,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::observation::ObservationLane;

    fn turn(number: usize) -> AgentTurnId {
        AgentTurnId::new(format!("turn-{number}")).expect("a turn identifier")
    }

    /// The record keeps the newest 64 turns: the 65th takes the oldest one out, and a turn that
    /// is recorded keeps the mark of its first start.
    #[test]
    fn the_record_of_first_marks_keeps_the_newest_64_turns_and_never_replaces_a_mark() {
        let lane = ObservationLane::new();
        let first = lane.privacy_mark();
        lane.set_private(true);
        let later = lane.privacy_mark();
        assert_ne!(first, later, "the two moments carry different marks");

        let mut marks = TurnMarks::default();
        marks.first_start(&turn(0), first);
        for number in 1..TURN_MARKS_KEPT {
            marks.first_start(&turn(number), later);
        }
        assert_eq!(marks.0.len(), TURN_MARKS_KEPT);
        marks.first_start(&turn(0), later);
        assert_eq!(
            marks.of(&turn(0)),
            Some(first),
            "a later start of a recorded turn takes the mark of its first start"
        );

        marks.first_start(&turn(TURN_MARKS_KEPT), later);
        assert_eq!(
            marks.0.len(),
            TURN_MARKS_KEPT,
            "the record stays at its bound"
        );
        assert_eq!(
            marks.of(&turn(0)),
            None,
            "the 65th turn took the oldest out"
        );
        assert_eq!(marks.of(&turn(1)), Some(later));
        assert_eq!(marks.of(&turn(TURN_MARKS_KEPT)), Some(later));

        marks.clear();
        assert_eq!(
            marks.of(&turn(1)),
            None,
            "an ended binding leaves no record"
        );
    }
}
