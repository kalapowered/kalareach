//! The agent's own words, from a qualified connector's stream to an instance's history.
//!
//! A connector's table can name the one notification that reports a completed item with its whole
//! text, which of the items it reports are the agent's message, and the places of the thread, of
//! the item's identifier and of the text ([`crate::broker::reading::WordsRoute`]). This module is
//! the one entry that joins that route to the history: it decodes a frame into `AgentWords` and
//! writes them with the one writer of the kind `message`, and nothing else in the worker does
//! either. The compiler keeps the decoder and the writer inside the broker's modules, and a case
//! that reads the sources keeps each to one call.
//!
//! # What gives a line
//!
//! A frame becomes one entry only when all of this holds:
//!
//! * the frame came from the upstream end of the connection, after it was recorded and forwarded:
//!   the one caller is the upstream receive path;
//! * the connection's table declares the route, and a binding of exactly the connection's package
//!   is live on the instance, neither ending nor revoked under a policy that disables a revoked
//!   release (the policy that only warns leaves it its standing; the one test that the mark of
//!   service stands on too); the connection is still the instance's own, and this is read again
//!   before the write;
//! * the frame is within the native frame limit, is JSON, and meets the route's conditions;
//! * the frame names, as non-empty strings, the thread, an identifier of at most 256 bytes, and
//!   the text;
//! * the thread is the instance's bound thread under the binding revision in force, and no
//!   selection is open or unknown;
//! * the instance runs a turn whose start was seen on this stream, and privacy mode has not
//!   changed since the turn's first start (a later start of the turn takes the first mark);
//! * the log holds no words of the same identity.
//!
//! Every other frame of the route gives no line and leaves a fixed reason and a count
//! ([`NoLine`]), never text.
//!
//! # Where the words go
//!
//! Into the instance's own log, where the entries of the stream already go, under the same rights,
//! filters and privacy hold. This module writes no notice, no journal, no file and no description
//! fact.
//!
//! # The lock
//!
//! The broker's lock is held for a moment to read where the instance stands, and again to check it
//! once more and write. The size test, the parse, the conditions and the decoding of the frame run
//! between the two, outside it, and the test of the method runs before either, in the owner of the
//! connection, which keeps the route's method from the day the connection opened.
//!
//! The stream's reader, which parses a frame under the lock, takes no frame of the words' method
//! ([`crate::broker::reading::Reading::reads_notification`] is false for it). The receive path
//! parses every frame of a connection under the lock (a whole parse and a count of member names),
//! up to the native frame limit, for this method as for every other.

use std::collections::BTreeMap;

use kr_protocol::ids::{
    AgentBindingRevision, ApplicationInstanceId, GatewayConnectionId, UpstreamMethod,
};
use kr_protocol::scalars::TimestampMs;

use crate::broker::gateway::MAX_NATIVE_FRAME_BYTES;
use crate::broker::observation::ObservationLane;
use crate::broker::reading::WordsRoute;
use crate::broker::semantic::{AgentWords, NotWords, WordsRefused};
use crate::broker::{Broker, BrokerState, PackageIdentity};

/// What a call of the one decoder or of the one writer of an agent's words must show.
///
/// The field is private to this module, so the one place that makes a value is
/// `Broker::write_agent_words`: a call of either from any other module of the broker does not
/// compile. Inside this module the compiler holds nothing back (a second making, or a second call,
/// would compile), and a case that reads the sources of the worker counts the makings and the two
/// calls here: one of each.
pub(in crate::broker) struct WordsEntry(());

/// Why a frame of the words' route gave no line. The reasons are fixed and carry no text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum NoLine {
    /// The connection's table does not qualify now: no route, no binding of exactly its package,
    /// an ending binding or a release revoked under a policy that disables it.
    NotQualified,
    /// The frame is longer than a native frame may be.
    FrameTooLong,
    /// The frame is not JSON.
    Unreadable,
    /// The frame reports an item the route's conditions do not pick: a person's message, a
    /// command's output, a reasoning item or a tool's result.
    NotTheAgentsMessage,
    /// The frame names no thread, or not as a non-empty string.
    NoThread,
    /// The frame names no identifier for the item, one that is too long, or not a string.
    NoItemIdentifier,
    /// The frame holds no text, or not a non-empty string.
    NoText,
    /// The frame names a thread that is not the one the instance is bound to: a thread the
    /// terminal never shows, or a sub-agent's.
    OtherThread,
    /// The frame was read under a binding revision that is not in force now.
    OtherRevision,
    /// A selection of a conversation is open or its outcome is unknown, so which thread the
    /// terminal is in is not known.
    SelectionUnsettled,
    /// The instance runs no turn whose start was seen on this stream.
    NoKnownTurn,
    /// The log holds words of this identity already.
    Repeated,
    /// Privacy mode changed after the turn began, so the words are not kept.
    PrivacyChanged,
    /// The instance's log has given every entry number it has.
    Exhausted,
}

impl NoLine {
    /// The fixed words for a reason, which are all that is said of it.
    #[must_use]
    pub const fn reason(self) -> &'static str {
        match self {
            Self::NotQualified => "the connector is not qualified to say where the words are",
            Self::FrameTooLong => "the frame is longer than a native frame",
            Self::Unreadable => "the frame is not readable as JSON",
            Self::NotTheAgentsMessage => "the item is not the agent's message",
            Self::NoThread => "the frame names no thread",
            Self::NoItemIdentifier => "the frame names no usable identifier for the item",
            Self::NoText => "the frame holds no text",
            Self::OtherThread => "the thread is not the one the instance is bound to",
            Self::OtherRevision => "the binding revision is not the one in force",
            Self::SelectionUnsettled => "a selection of a conversation is open or unknown",
            Self::NoKnownTurn => "no turn is known",
            Self::Repeated => "the item was written already",
            Self::PrivacyChanged => "privacy mode changed after the turn began",
            Self::Exhausted => "the history has given every entry number it has",
        }
    }
}

impl From<NotWords> for NoLine {
    fn from(refused: NotWords) -> Self {
        match refused {
            NotWords::Conversation => Self::NoThread,
            NotWords::Message => Self::NoItemIdentifier,
            NotWords::Text => Self::NoText,
        }
    }
}

impl From<WordsRefused> for NoLine {
    fn from(refused: WordsRefused) -> Self {
        match refused {
            // The instance is the connection's own, so another instance's words cannot arrive; a
            // mix-up would be refused as not qualified.
            WordsRefused::OtherInstance => Self::NotQualified,
            WordsRefused::OtherConversation => Self::OtherThread,
            WordsRefused::OtherRevision => Self::OtherRevision,
            WordsRefused::NoKnownTurn => Self::NoKnownTurn,
            WordsRefused::Repeated => Self::Repeated,
            WordsRefused::PrivacyChanged => Self::PrivacyChanged,
            WordsRefused::Exhausted => Self::Exhausted,
        }
    }
}

/// What the first look under the lock found: the route, the package that declares it, the
/// instance and the revision in force.
struct Start {
    route: WordsRoute,
    package: PackageIdentity,
    instance: ApplicationInstanceId,
    revision: AgentBindingRevision,
}

impl BrokerState {
    /// Reads what a frame of the words' route is decoded under, where the connection is qualified.
    fn words_start(&self, connection: GatewayConnectionId) -> Result<Start, NoLine> {
        let instance = self
            .gateway
            .instance_of(connection)
            .ok_or(NoLine::NotQualified)?;
        // The frame is read on the connection the qualification was read on.
        if !self.is_the_native_connection(instance, connection) {
            return Err(NoLine::NotQualified);
        }
        let (route, package) = self.words_route_of(instance).ok_or(NoLine::NotQualified)?;
        let revision = self
            .instances
            .get(&instance)
            .ok_or(NoLine::NotQualified)?
            .binding_revision;
        Ok(Start {
            route,
            package,
            instance,
            revision,
        })
    }

    /// Returns true when `connection` is the native connection the instance has now: the one its
    /// qualification is read on. An instance can take a new connection, and a frame of the old one
    /// then says nothing of the new one's table.
    fn is_the_native_connection(
        &self,
        instance: ApplicationInstanceId,
        connection: GatewayConnectionId,
    ) -> bool {
        self.gateway
            .native_connection_of(instance)
            .map(|held| held.connection)
            == Some(connection)
    }

    /// Returns true when `method` is the connection's route of the agent's words and the turn that
    /// runs on its instance began under a mark that privacy mode has since moved off (or stands on
    /// now): words of that turn are kept by no writer, and the observation entry of the route's own
    /// frame is not retained for a replay either. A frame of any other method is not asked about
    /// the turn.
    pub(super) fn is_the_words_of_a_turn_that_crossed_privacy_mode(
        &self,
        connection: GatewayConnectionId,
        method: &UpstreamMethod,
        lane: &ObservationLane,
    ) -> bool {
        let routed = self
            .gateway
            .connection(connection)
            .and_then(|held| held.reading.as_ref())
            .and_then(|reading| reading.agent_message.as_ref())
            .is_some_and(|route| &route.method == method);
        routed
            && self
                .gateway
                .instance_of(connection)
                .and_then(|instance| self.instances.get(&instance))
                .and_then(|instance| {
                    let turn = instance.turn_id.as_ref()?;
                    instance.turn_marks.of(turn)
                })
                .is_some_and(|mark| !lane.unchanged_since(mark))
    }

    /// Checks everything once more and writes the words, under the lock.
    ///
    /// What was read before is not trusted: the connection, the qualification, the thread the
    /// instance is bound to, the revision, the turn and its privacy mark are those of this moment.
    fn write_words(
        &mut self,
        entry: &WordsEntry,
        connection: GatewayConnectionId,
        words: AgentWords,
        now: TimestampMs,
    ) -> Result<(), NoLine> {
        let instance_id = words.instance();
        if !self.is_the_native_connection(instance_id, connection) {
            return Err(NoLine::NotQualified);
        }
        match self.words_route_of(instance_id) {
            Some((_, package)) if &package == words.package() => {}
            _ => return Err(NoLine::NotQualified),
        }
        let instance = self
            .instances
            .get_mut(&instance_id)
            .ok_or(NoLine::NotQualified)?;
        if instance.thread_unread.is_some() || instance.stream.reason().is_some() {
            return Err(NoLine::SelectionUnsettled);
        }
        // The privacy mark is that of the turn that is running, taken where its first start was
        // seen here.
        let Some(admitted) = instance
            .turn_id
            .as_ref()
            .and_then(|turn| instance.turn_marks.of(turn))
        else {
            return Err(NoLine::NoKnownTurn);
        };
        let under = instance.observed_under();
        let thread = instance.thread_id.clone();
        let written = instance
            .semantic
            .append_agent_words(
                entry,
                words,
                instance_id,
                thread.as_ref(),
                now,
                under,
                admitted,
            )
            .map(|_| ())
            .map_err(NoLine::from);
        // A line written is service proven at this moment.
        if written.is_ok() {
            self.mark_words_served(now);
        }
        written
    }

    fn count_no_line(&mut self, reason: NoLine) {
        let held = self.words_no_line.entry(reason).or_insert(0);
        *held = held.saturating_add(1);
    }
}

impl Broker {
    /// Returns the method of the connection's route of the agent's own words, where its table
    /// declares one.
    ///
    /// The route belongs to the table the connection was opened on, which does not change while it
    /// is open, so the owner of the connection asks once and tests every frame against the answer
    /// without the lock.
    #[must_use]
    pub(super) fn words_method_of(
        &self,
        connection: GatewayConnectionId,
    ) -> Option<UpstreamMethod> {
        self.state()
            .gateway
            .connection(connection)
            .and_then(|held| held.reading.as_ref())
            .and_then(|reading| reading.agent_message.as_ref())
            .map(|route| route.method.clone())
    }

    /// Reads one frame of the words' route that the upstream sent, after it was recorded and
    /// forwarded, and writes the agent's own words it holds, where it holds them.
    ///
    /// The caller has tested the frame's method against [`Self::words_method_of`]. A frame that
    /// gives no line is counted under its reason ([`Self::words_given_no_line`]).
    pub(super) fn read_agent_words(
        &self,
        connection: GatewayConnectionId,
        frame: &[u8],
        now: TimestampMs,
    ) {
        if let Err(reason) = self.write_agent_words(connection, frame, now) {
            self.state().count_no_line(reason);
        }
    }

    /// Stops the next frame of the words' route after it is decoded and before the write checks
    /// again, on the thread that reads it, for this host's own tests: the one place where the
    /// instance can change under a frame that is already read.
    ///
    /// Returns the end that says a frame has arrived there and the end that lets it go on. It takes
    /// no frame and returns no word, and the frame goes through the upstream's own receive path to
    /// get there: nothing here makes an agent's words or writes them. It is compiled away in every
    /// shipped build.
    #[cfg(feature = "testing")]
    pub fn pause_before_a_words_write(
        &self,
    ) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (arrived, watch) = std::sync::mpsc::channel();
        let (release, go) = std::sync::mpsc::channel();
        *self
            .words_pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((arrived, go));
        (watch, release)
    }

    /// Waits, blocking this thread, at an armed pause before a write of the words.
    #[cfg(feature = "testing")]
    fn at_words_pause(&self) {
        let armed = self
            .words_pause
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some((arrived, go)) = armed {
            let _ = arrived.send(());
            let _ = go.recv();
        }
    }

    fn write_agent_words(
        &self,
        connection: GatewayConnectionId,
        frame: &[u8],
        now: TimestampMs,
    ) -> Result<(), NoLine> {
        // The limit holds before anything reads the frame.
        if frame.len() > MAX_NATIVE_FRAME_BYTES {
            return Err(NoLine::FrameTooLong);
        }
        // Neither the parse nor the decoding runs under the lock.
        let body =
            serde_json::from_slice::<serde_json::Value>(frame).map_err(|_| NoLine::Unreadable)?;
        let start = self.state().words_start(connection)?;
        if !start.route.picks(&body) {
            return Err(NoLine::NotTheAgentsMessage);
        }
        let entry = WordsEntry(());
        let words = AgentWords::decode(
            &entry,
            &start.route.places,
            &body,
            start.instance,
            start.revision,
            &start.package,
        )
        .map_err(NoLine::from)?;
        #[cfg(feature = "testing")]
        self.at_words_pause();
        self.state().write_words(&entry, connection, words, now)
    }

    /// Returns how many frames of the words' route gave no line for one reason.
    ///
    /// A count and a fixed reason are all that is kept of such a frame.
    #[must_use]
    pub fn words_given_no_line(&self, reason: NoLine) -> u64 {
        self.state()
            .words_no_line
            .get(&reason)
            .copied()
            .unwrap_or(0)
    }

    /// Returns every reason that has a count, with the count.
    #[must_use]
    pub fn words_given_no_line_by_reason(&self) -> BTreeMap<NoLine, u64> {
        self.state().words_no_line.clone()
    }
}

/// What the cases of the decoder and of the writer, which stand in the module of the log, call
/// them with. It exists in a test build alone, and no source of the product reads it.
#[cfg(test)]
pub(in crate::broker) mod tests {
    use super::WordsEntry;

    pub(in crate::broker) const fn an_entry() -> WordsEntry {
        WordsEntry(())
    }
}
