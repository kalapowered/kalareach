//! The canonical grid, the filtered stream and the presentation each terminal is served.
//!
//! A worker owns the raw byte stream: what the application wrote, in order, with a cursor. Section
//! 8 is explicit that it must own the *interpretation* as well, because the moment two terminals
//! can see one session the ordinary assumption that the terminal in front of you is the terminal
//! stops being true. Column counts decide where lines wrap and where the cursor is; a query has
//! exactly one correct answer and exactly one place to come from; a bell, a clipboard write and a
//! notification happen once, to one destination.
//!
//! This module is where a session holds [`kr_term::Engine`] and where every consequence of holding
//! it is decided.
//!
//! # What passing the stream through the engine changes
//!
//! | | Before | Through the engine |
//! | --- | --- | --- |
//! | A query the application sends | reaches every attached terminal, and each answers | consumed; the broker answers once, into the application's own input |
//! | A bell, clipboard write or notification | reaches every attached terminal | routed to the one attachment holding the input lease |
//! | A sequence the profile does not name | forwarded and hoped to be harmless | consumed, with a rate-limited diagnostic |
//! | A terminal of another size | sent bytes that assume the session's width | shown the canonical grid, clipped to the size it has |
//! | A terminal that reconnects | replayed the raw history it missed | given a side-effect-free restoration of the screen as it is now |
//!
//! # The two presentations
//!
//! | Presentation | What it receives | When it applies |
//! | --- | --- | --- |
//! | `direct` | the spans of the raw stream the engine says a terminal may take unchanged | the terminal is exactly the canonical size and the stream is still carryable |
//! | `viewport` | a rendering of the canonical grid, clipped to the terminal's own size | every other case |
//!
//! Direct mode is *qualified*, not assumed: the engine reports the point at which the stream stops
//! being something a physical terminal can be handed, and an attachment moves to a projection there
//! rather than being sent bytes that would leave its screen wrong. A direct attachment is only ever
//! handed complete spans the engine has cleared, each one beginning where a sequence begins, so
//! there is no moment at which it could be handed the middle of an escape sequence.

use std::sync::Arc;

use kr_protocol::attachment::ViewportPosition;
use kr_protocol::ids::{AttachmentId, InputLeaseEpoch};
use kr_protocol::projection::ProjectionResetReason;
use kr_protocol::scalars::U64;
use kr_protocol::session::Dimensions;
use kr_term::budget::GridSize;
use kr_term::engine::{Engine, EngineConfig, FeedOutcome};
use kr_term::lane::{DrainBudget, LaneGate};
use kr_term::modes::KeyboardEncoding;
use kr_term::sideeffect::{LeaseHolder, SideEffect};
use kr_term::snapshot::{Snapshot, Viewport, restoration_operations};

use crate::error::{Result, WorkerError};
use crate::render::{Restoration, render};

/// The most raw output the host keeps so a span the engine clears later can still be produced.
///
/// Trimming to the engine's committed offset is exactly what a valid forward span needs, and it is
/// not a memory bound on its own: a control string that never terminates leaves the committed
/// offset where it is while the lexer keeps discarding its payload in constant space. This bounds
/// what the host keeps, and a span that then cannot be produced is reported as lost rather than
/// skipped, which resynchronises every subscriber.
pub const MAX_RETAINED_TAIL: usize = 1024 * 1024;

/// The largest batch of query answers written into the application in one go.
///
/// The lane is already bounded by its own limits; this bounds what one read of the terminal can
/// turn into in one write, so a burst of queries cannot become one enormous write.
pub const MAX_REPLY_BYTES: usize = 4 * 1024;

/// One answer the response lane released for the application's input.
///
/// It carries the moment the lane stops thinking the answer worth writing, because the lane's
/// deadline is measured from when the answer was offered and the answer can wait a long time after
/// that in the queue for the terminal, behind an application that has stopped reading.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaneReply {
    /// The bytes of the answer.
    pub bytes: Vec<u8>,
    /// When the lane stops thinking the answer worth writing, on the lane's own clock, in
    /// milliseconds. Nothing when the lane set no deadline.
    pub expires_at_ms: Option<u64>,
    /// Whether the answer is a cursor position report, the one reply a root editor waits for
    /// ahead of the rest.
    pub cursor_report: bool,
}

impl LaneReply {
    fn of(reply: &kr_term::lane::Response) -> Self {
        Self {
            bytes: reply.bytes().to_vec(),
            expires_at_ms: (reply.expires_at_ms() != 0).then_some(reply.expires_at_ms()),
            cursor_report: matches!(reply.kind(), kr_term::lane::ResponseKind::CursorPosition),
        }
    }
}

/// A span of the raw stream a direct attachment may be shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectSpan {
    /// Where the span starts in the raw stream.
    pub cursor: u64,
    /// The bytes, as the application wrote them.
    pub bytes: Vec<u8>,
    /// The ranges of `bytes`, in order, that only describe the screen: a title, the target of a
    /// link, a working directory, a shell's marks. The recipient of a share is sent the rest of the
    /// span, and the gaps it leaves are positions of the raw stream like any other.
    pub behind_the_screen: Vec<std::ops::Range<usize>>,
}

/// What one batch of raw output became.
#[derive(Clone, Debug, Default)]
pub struct Filtered {
    /// Spans of the raw stream a direct attachment may be shown, each with its own cursor.
    ///
    /// The cursors are positions in the raw stream, so they stay comparable with the session's
    /// history and with a snapshot's own cursor. They are not contiguous: what the engine withheld
    /// leaves a gap, which is the point.
    pub direct: Vec<DirectSpan>,
    /// The side effects that belong to the one attachment holding the input lease, in the order
    /// the application caused them.
    pub effects: Vec<crate::output::OwedEffect>,
    /// What the host owes the application, to be written into its terminal input.
    pub replies: Vec<LaneReply>,
    /// Where the stream stopped being something a direct attachment can take unchanged.
    pub projection_required_at: Option<u64>,
    /// Whether the projection generation advanced, which invalidates every client's screen.
    pub projection_reset: bool,
    /// Whether a span the engine cleared named bytes this host could no longer produce.
    ///
    /// It should never happen: the retained window begins at the engine's own committed offset, and
    /// nothing before that can be forwarded afterwards. If it ever does, the direct stream has a
    /// hole in it, and a hole a client is not told about is the one failure section 9 forbids.
    pub lost: bool,
    /// Side effects that had no attachment to go to and became host events.
    pub host_events: Vec<SideEffect>,
    /// The spans of the raw stream, as cursors, that are control strings no reader of the raw
    /// stream may be given as written: what a terminal takes for a file or a picture, among them.
    pub withheld_strings: Vec<(u64, u64)>,
}

impl Filtered {
    /// Returns whether this batch carries nothing at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.direct.is_empty()
            && self.effects.is_empty()
            && self.replies.is_empty()
            && self.host_events.is_empty()
            && self.projection_required_at.is_none()
            && !self.projection_reset
            && !self.lost
    }

    /// Takes everything another batch carries into this one.
    ///
    /// The two are consecutive parts of one stream, so the cursors each piece carries keep them in
    /// order; nothing here has to know which came first.
    pub fn absorb(&mut self, other: Self) {
        self.direct.extend(other.direct);
        self.effects.extend(other.effects);
        self.replies.extend(other.replies);
        self.host_events.extend(other.host_events);
        self.withheld_strings.extend(other.withheld_strings);
        self.projection_required_at = self.projection_required_at.or(other.projection_required_at);
        self.projection_reset |= other.projection_reset;
        self.lost |= other.lost;
    }
}

/// Where one client's window sits in the session's rows.
///
/// The live screen from its first line is where every attachment starts and where it returns to.
/// A window above it is named by a stable row identifier, because the live screen moves whenever
/// the application writes and a window measured from it would slide away from what the person is
/// reading. A window further down the live screen is named by its line, for the opposite reason: it
/// is on the live screen, and it goes on showing the same lines of it as the application writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewportAnchor {
    /// The live screen, from this line of it.
    Live(u32),
    /// The retained row the window starts at.
    History(i64),
}

impl Default for ViewportAnchor {
    /// The live screen from its first line.
    fn default() -> Self {
        Self::Live(0)
    }
}

impl ViewportAnchor {
    /// Whether this window is above the live screen.
    #[must_use]
    pub const fn is_history(self) -> bool {
        matches!(self, Self::History(_))
    }

    /// The stable row a window above the live screen starts at, or `None` for one on it.
    #[must_use]
    pub const fn history_row(self) -> Option<i64> {
        match self {
            Self::History(row) => Some(row),
            Self::Live(_) => None,
        }
    }

    /// Where this window is, as a viewport report's answer says it.
    ///
    /// A row for a window above the live screen, a line for one further down it, and nothing for
    /// the live screen from its first line, which is what no position at all means.
    #[must_use]
    pub fn position(self) -> Option<ViewportPosition> {
        match self {
            Self::History(row) => Some(ViewportPosition::Row(U64::new(
                u64::try_from(row).unwrap_or_default(),
            ))),
            Self::Live(0) => None,
            Self::Live(line) => Some(ViewportPosition::Line(U64::new(u64::from(line)))),
        }
    }
}

/// What one client is looking through: a size, a place in the session's rows, a first column, and
/// the revision of that window.
///
/// They travel together because none of them answers the question on its own. A size says how much
/// of the grid the window holds; the anchor and the column say which part of it. A caller that
/// carried only the size would draw the right number of cells from the wrong place. The revision
/// is what every screen drawn for the window names, so a client can tell which window a screen is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    /// The attachment's own physical dimensions.
    pub dimensions: Dimensions,
    /// Where the window sits in the rows.
    pub anchor: ViewportAnchor,
    /// The first canonical column the window shows, as the attachment asked for it. The window is
    /// drawn from it held to the grid, which a canonical resize can make narrower than it was.
    pub column: u32,
    /// The revision of the window, which the host advances whenever it changes.
    pub revision: u64,
}

impl Window {
    /// A window of these dimensions on the live screen, from its first line and column.
    #[must_use]
    pub const fn live(dimensions: Dimensions) -> Self {
        Self {
            dimensions,
            anchor: ViewportAnchor::Live(0),
            column: 0,
            revision: 0,
        }
    }
}

/// Where a viewport report left one attachment's window, which is what its answer says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Landed {
    /// How the attachment now displays the canonical grid.
    pub presentation: kr_protocol::attachment::TerminalPresentationMode,
    /// Why it is shown a viewport, or `None` when it is shown the session's own stream.
    pub presentation_reason: Option<kr_protocol::attachment::PresentationReason>,
    /// Where the window ended up: a row above the live screen, a line of the live screen below its
    /// first, or `None` for the live screen from its first line.
    pub position: Option<kr_protocol::attachment::ViewportPosition>,
    /// The first canonical column the window ended up at.
    pub column: u64,
    /// The revision of the window after the report.
    pub window_revision: u64,
}

/// The text of the screen that is showing ([`TerminalEngine::visible_text`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VisibleText {
    /// The lines, top to bottom.
    pub lines: Vec<String>,
    /// Whether the grid cut a row to keep it inside its byte bound, so a line is not all of its row.
    pub cut: bool,
}

/// The canonical grid of one session.
pub struct TerminalEngine {
    engine: Engine,
    canonical: Dimensions,
    /// Set when the engine says a direct attachment can no longer take the stream unchanged.
    ///
    /// It is cleared by a projection reset, because a reset is the engine starting the projection
    /// again from a screen it fully describes.
    projection_required: bool,
    /// The raw bytes the engine has not committed yet, so a span it clears later can be resolved.
    ///
    /// It begins at the engine's own committed offset and is trimmed to it after every call, which
    /// is exactly what is needed and no more: a span the engine emits names committed bytes, and
    /// nothing before the committed offset can be emitted afterwards. The engine's own lexer
    /// bounds how much it can be collecting, so this is bounded with it.
    tail: Vec<u8>,
    /// The raw cursor `tail` starts at.
    tail_cursor: u64,
    /// Whether the session's initial palette has been chosen.
    ///
    /// Once, at creation. A second choice is a change to the session's palette, which is a terminal
    /// mutation with an authority of its own and not something a creation-time seam may make.
    palette_chosen: bool,
    /// The clock every window the engine keeps is measured on: how long a reply waits for the
    /// response lane, the replies it may write in a second, how often one kind of diagnostic is
    /// published, and how long a transition into live byte forwarding waits for a boundary.
    ///
    /// It is the session's continuous clock, which a suspension moves and a set wall clock does not,
    /// and it is held here, not passed with each call, so that no call can measure one window on
    /// one clock and read it on another.
    clock: Arc<dyn kr_ipc::clock::SharedClock>,
}

impl std::fmt::Debug for TerminalEngine {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TerminalEngine")
            .field("canonical", &self.canonical)
            .field("projection_required", &self.projection_required)
            .finish_non_exhaustive()
    }
}

/// Describes a keyboard encoding for a refusal a caller reads.
#[must_use]
pub(crate) fn describe_keyboard(encoding: KeyboardEncoding) -> String {
    match encoding {
        KeyboardEncoding::Legacy => "the ordinary terminal encoding".to_owned(),
        KeyboardEncoding::Kitty(flags) => {
            format!("the Kitty keyboard protocol with flags {flags}")
        }
        KeyboardEncoding::ModifyOtherKeys(level) => format!("modifyOtherKeys level {level}"),
    }
}

impl TerminalEngine {
    /// Builds the canonical grid of a session of these dimensions, whose windows are measured on
    /// `clock`.
    ///
    /// # Errors
    ///
    /// Returns an error when the dimensions are outside what a canonical grid may be.
    pub fn new(canonical: Dimensions, clock: Arc<dyn kr_ipc::clock::SharedClock>) -> Result<Self> {
        Self::for_backend(
            canonical,
            clock,
            if cfg!(windows) {
                kr_term::policy::Backend::ConPty
            } else {
                kr_term::policy::Backend::UnixPty
            },
        )
    }

    /// Builds the canonical grid of a session whose terminal is owned by `backend`.
    ///
    /// Which backend owns the terminal decides what the engine does with a request only one of them
    /// can make. Mode 9001 is the whole of it: on a Windows pseudo-console it is a real request
    /// from the backend this worker owns, and the session records what it asked for; anywhere else
    /// it is meaningless and is reported as such.
    ///
    /// # Errors
    ///
    /// Returns an error when the dimensions are outside what a canonical grid may be.
    pub(crate) fn for_backend(
        canonical: Dimensions,
        clock: Arc<dyn kr_ipc::clock::SharedClock>,
        backend: kr_term::policy::Backend,
    ) -> Result<Self> {
        let size = grid_size(canonical)?;
        let engine = Engine::new(EngineConfig {
            size,
            policy: kr_term::policy::Policy {
                backend,
                ..kr_term::policy::Policy::DEFAULT
            },
            ..EngineConfig::DEFAULT
        })
        .map_err(term_failure)?;
        Ok(Self {
            engine,
            canonical,
            projection_required: false,
            tail: Vec::new(),
            tail_cursor: 0,
            palette_chosen: false,
            clock,
        })
    }

    /// Returns the clock the engine's windows, the response lane's deadlines among them, are
    /// measured on.
    #[must_use]
    pub(crate) fn clock(&self) -> Arc<dyn kr_ipc::clock::SharedClock> {
        Arc::clone(&self.clock)
    }

    /// Reads the clock the engine's windows are measured on, in milliseconds.
    ///
    /// It is a reading of the continuous clock: meaningful beside another reading of it, and not as
    /// a time of day.
    #[must_use]
    pub fn now_ms(&self) -> u64 {
        self.clock.boot_elapsed_ms()
    }

    /// Sets whether the rows that leave the live screen are kept.
    ///
    /// Turning it off gives up every row held above the live screen and keeps none from then on;
    /// the live screen is not changed. A window above the live page is installed again by the next
    /// publish, which holds the oldest row that survives ([`Self::projection_advance`]). Turning it
    /// on starts a history with no rows.
    pub fn set_history_kept(&mut self, kept: bool) {
        self.engine.set_history_kept(kept);
    }

    /// Returns the session's canonical dimensions.
    #[must_use]
    pub const fn canonical(&self) -> Dimensions {
        self.canonical
    }

    /// Includes pending text and incomplete sequences that have not committed yet.
    pub(crate) const fn read_offset(&self) -> u64 {
        self.engine.read_offset()
    }

    /// Returns the raw cursor the engine has *committed* to.
    ///
    /// It lags what has been read by whatever the parser is still collecting, which is what stops a
    /// client holding a cursor for output it has not been given.
    #[must_use]
    pub fn output_cursor(&self) -> u64 {
        self.engine.output_cursor()
    }

    /// Returns the output cursor of a parser-ground boundary, when the parser is on one.
    ///
    /// This is where live byte forwarding may begin, and it is the only place it may: anywhere else
    /// is inside an incomplete UTF-8 scalar or an incomplete control sequence, and a physical
    /// terminal handed the middle of one draws something nobody wrote. The same cursor is what a
    /// snapshot taken here names, so the screen and the byte stream meet exactly.
    #[must_use]
    pub fn ground_boundary(&self) -> Option<u64> {
        self.engine.ground_boundary()
    }

    /// Returns whether a direct attachment can still be handed the raw stream.
    #[must_use]
    pub const fn direct_is_carryable(&self) -> bool {
        !self.projection_required
    }

    /// Follows the session's canonical geometry.
    ///
    /// # Errors
    ///
    /// Returns an error when the grid cannot be that size, including
    /// [`WorkerError::ResourceUnavailable`] when what both screen buffers would hold at that size
    /// does not fit the session's budget. Nothing is allocated and nothing moves in that case.
    pub fn resize(&mut self, canonical: Dimensions) -> Result<()> {
        let size = grid_size(canonical)?;
        let now_ms = self.now_ms();
        self.engine.resize(size, now_ms).map_err(term_failure)?;
        self.canonical = canonical;
        // A resize advances the engine's projection, so every client's screen is described again
        // from a snapshot rather than continued from one taken at another size. The retained bytes
        // are kept: the lexer's position does not move, so a sequence that was arriving across the
        // resize still has to be resolvable when it completes.
        self.projection_required = false;
        Ok(())
    }

    /// Records who holds the input lease, which is where a side effect goes.
    pub const fn set_lease_holder(&mut self, holder: Option<AttachmentId>, epoch: InputLeaseEpoch) {
        let lease = match holder {
            Some(attachment) => LeaseHolder::new(attachment, epoch),
            None => LeaseHolder::none(),
        };
        self.engine.set_lease_holder(lease);
    }

    /// Feeds one batch of raw output through the canonical grid.
    ///
    /// `cursor` is where the batch starts in the raw stream, which must be where the engine has
    /// consumed to: the grid and the history are two views of one stream, and a disagreement about
    /// where a byte is would put a snapshot's cursor somewhere the history does not have.
    pub fn feed(&mut self, cursor: u64, bytes: &[u8], gate: LaneGate) -> Filtered {
        let now_ms = self.now_ms();
        debug_assert_eq!(
            self.engine.read_offset(),
            cursor,
            "the canonical grid and the retained history are two views of one stream"
        );
        let outcome = self.engine.feed(bytes, now_ms);
        self.tail.extend_from_slice(bytes);
        self.collect(&outcome, gate, now_ms)
    }

    /// The cursor before which every byte of the raw stream belongs to a finished event, which is
    /// where a reader that may not be given a sequence still in flight has to stop.
    #[must_use]
    pub const fn settled_cursor(&self) -> u64 {
        self.engine.settled_cursor()
    }

    /// Returns the encoding an input path must produce to control this application.
    ///
    /// The canonical parser is the only thing that knows it. Every answer is a demand on the
    /// controller, the ordinary one included: a terminal left in an enhanced protocol by whatever
    /// ran before this attachment sends key events an application expecting the ordinary encoding
    /// reads as something else entirely, which is the same failure as the other direction.
    #[must_use]
    pub fn keyboard_negotiated(&self) -> KeyboardEncoding {
        self.engine.modes().keyboard_encoding()
    }

    /// Describes that encoding for a refusal a caller reads.
    #[must_use]
    pub fn keyboard_in_force(&self) -> String {
        describe_keyboard(self.keyboard_negotiated())
    }

    /// Returns what the console's key records are spelled as, from what the application and the
    /// backend have asked for so far.
    ///
    /// Only the canonical parser knows it, and a Unix worker's is always legacy input: mode 9001 is
    /// recorded for a pseudo-console backend alone.
    #[must_use]
    pub(crate) fn console_input(&self) -> crate::input_domain::ConsoleInput {
        let modes = self.engine.modes();
        crate::input_domain::ConsoleInput {
            fidelity: modes.backend_input_fidelity(),
            keyboard: kr_term::win32::Keyboard {
                application_cursor_keys: modes.is_set(kr_term::modes::ModeKind::Dec, 1),
                negotiated: modes.keyboard_encoding(),
            },
        }
    }

    /// Returns whether the application has bracketed paste on, as the canonical parser has it.
    #[must_use]
    pub fn bracketed_paste(&self) -> bool {
        self.engine.bracketed_paste()
    }

    /// Returns whether replies are still waiting in the response lane, whether the gate holds them
    /// back or one drain was not enough to take them all.
    #[must_use]
    pub fn replies_pending(&self) -> bool {
        self.engine.lane().pending() > 0
    }

    /// Returns when the first reply that waits in the response lane lapses, as a reading of the
    /// session's continuous clock, when any does.
    #[must_use]
    pub fn next_reply_expiry_ms(&self) -> Option<u64> {
        self.engine.lane().next_expiry_ms()
    }

    /// Returns how many replies the response lane has dropped because each waited past its
    /// deadline, for this host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn replies_expired(&self) -> u64 {
        self.engine.lane().degradation().expired
    }

    /// Takes whatever the response lane is allowed to write right now.
    ///
    /// The lane holds a reply back while a bracketed paste or a human input frame is open, so the
    /// moment one of those closes is a moment to look again. Nothing else in the engine changes.
    ///
    /// This is the look the session makes with the gate as it really stands, so it is also where the
    /// lane learns that the root editor is no longer owed the reply to its cursor question.
    ///
    /// `room` is what the writer's queue can still hold of the host's own answers. The lane gives up
    /// no more than that, and no more than one drain may take: an answer past either stays in the
    /// lane, under its own deadline, until a later drain finds room for it.
    pub fn drain_replies(&mut self, gate: LaneGate, room: DrainBudget) -> Vec<LaneReply> {
        let now_ms = self.now_ms();
        if !gate.cursor_report_first {
            self.engine.lane_mut().end_hold();
        }
        let budget = DrainBudget {
            bytes: room.bytes.min(MAX_REPLY_BYTES),
            replies: room.replies,
        };
        self.engine
            .lane_mut()
            .drain_within(gate, budget, now_ms)
            .iter()
            .map(LaneReply::of)
            .collect()
    }

    /// Reads the engine's own rate-limited diagnostic totals.
    ///
    /// The engine consumes a sequence the profile does not name and counts it rather than
    /// forwarding it. Nothing is lost: the totals are here.
    #[must_use]
    pub fn diagnostics(&self) -> Vec<(kr_term::diag::DiagnosticKind, u64)> {
        self.engine.diagnostic_totals()
    }

    /// Settles the screen when the stream goes quiet.
    ///
    /// The last scalar of a run waits to see whether a combining mark follows it, so a screen that
    /// has stopped changing is only final once this has run.
    pub fn quiesce(&mut self, gate: LaneGate) -> Filtered {
        let now_ms = self.now_ms();
        let outcome = self.engine.quiesce(now_ms);
        self.collect(&outcome, gate, now_ms)
    }

    /// Returns the part of the grid a window of these dimensions and this column looks at.
    ///
    /// Nothing is reflowed, so a terminal narrower than the session sees a span of each line rather
    /// than a rewrapped approximation of all of it: the span that starts at the window's column,
    /// held to the last column the whole window still fits from. The top row is filled in when the
    /// snapshot is taken, because it is the snapshot that says which canonical rows the page
    /// currently holds.
    #[must_use]
    pub fn viewport_for(&self, window: Window) -> Viewport {
        let rows = u32::try_from(window.dimensions.rows.get()).unwrap_or(u32::MAX);
        let cols = u32::try_from(window.dimensions.columns.get()).unwrap_or(u32::MAX);
        let canonical = grid_size(self.canonical).unwrap_or(GridSize::new(1, 1));
        let cols = cols.min(canonical.cols);
        Viewport {
            top_row: 0,
            rows: rows.min(canonical.rows),
            left_col: window.column.min(canonical.cols - cols),
            cols,
        }
    }

    /// Returns the bytes that put a terminal into the session's current screen.
    ///
    /// This is what an attachment is given instead of replayed history. Nothing in it can ring,
    /// copy, notify, download, launch or ask anything, because the operations it is built from
    /// have no member that can.
    /// Returns the bytes that put a terminal into the session's current screen.
    ///
    /// Taking a snapshot settles the screen, which releases whatever the engine was holding back.
    /// Those bytes belong to every direct attachment, so they come back with the restoration rather
    /// than disappearing inside one subscriber's snapshot.
    pub fn restoration(
        &mut self,
        dimensions: Dimensions,
        gate: LaneGate,
        keyboard: crate::render::Keyboard,
        scope: crate::render::Scope,
    ) -> (u64, Restoration, Filtered) {
        let now_ms = self.now_ms();
        let viewport = self.viewport_for(Window::live(dimensions));
        let (snapshot, settled) = self.engine.snapshot(viewport, now_ms);
        let settled = self.collect(&settled, gate, now_ms);
        let (cursor, restoration) = rendered(snapshot, viewport, keyboard, scope);
        (cursor, restoration, settled)
    }

    /// What a restoration drawn right now would not carry, without drawing one for anybody.
    ///
    /// The screen is read as it stands, so a caller that wants the settled one has settled it. It
    /// is how the host finds out that a terminal it keeps on a projection because of what an
    /// earlier restoration left out could be given the screen exactly now.
    #[must_use]
    pub fn carried_by_restoration(
        &self,
        dimensions: Dimensions,
        keyboard: crate::render::Keyboard,
        scope: crate::render::Scope,
    ) -> crate::render::Carried {
        let viewport = self.viewport_for(Window::live(dimensions));
        let snapshot = self.engine.screen_with_rows(viewport);
        rendered(snapshot, viewport, keyboard, scope).1.carried
    }

    /// Records where this session's initial palette came from.
    ///
    /// Section 8 fixes the palette at creation and forbids succession from changing it, so this is
    /// called once, before the session has produced anything. After that the palette is the
    /// session's own: a second attachment whose terminal has different colours is shown these.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::InvalidArgument`] once the session has produced output, because a
    /// palette chosen then would be a change to a screen somebody is already looking at rather
    /// than the provenance of the one it started with.
    pub fn set_initial_palette(&mut self, choice: crate::snapshot::PaletteChoice) -> Result<()> {
        // What the engine has *read*, not what it has committed. A session whose first read was an
        // incomplete escape sequence, or whose first character is still held for a combining mark,
        // has produced output whose committed cursor is still zero; a palette chosen then would be
        // a change to a screen rather than the provenance of the one it started with.
        if self.engine.read_offset() > 0 || self.palette_chosen {
            return Err(WorkerError::InvalidArgument(
                "the session's palette is fixed at creation and this session has already produced \
                 output"
                    .to_owned(),
            ));
        }
        self.engine.adopt_palette(choice.palette());
        self.palette_chosen = true;
        Ok(())
    }

    /// Where the session's palette came from.
    #[must_use]
    pub fn palette_source(&self) -> kr_term::palette::PaletteSource {
        self.engine.palette().source()
    }

    /// Which buffer the canonical grid is showing.
    #[must_use]
    pub fn active_buffer(&self) -> kr_term::snapshot::ActiveBuffer {
        if self.engine.grid().alternate_active() {
            kr_term::snapshot::ActiveBuffer::Alternate
        } else {
            kr_term::snapshot::ActiveBuffer::Primary
        }
    }

    /// The text of the visible lines of the buffer that is showing, top to bottom.
    ///
    /// Each line is what its cells print, with the gaps between runs filled with spaces and the
    /// blanks at its end dropped, and the blank lines at the bottom are dropped too, so a screen
    /// that is mostly empty is a few lines and not a page of nothing. The buffer that is not
    /// showing and what has scrolled off are not here: this is the screen as a viewer first sees
    /// it, and nothing behind it. A row the grid had to cut to keep inside its byte bound is
    /// counted, so a caller that must show all of the screen can tell it did not get all of it.
    #[must_use]
    pub fn visible_text(&self) -> VisibleText {
        let rows = self.engine.grid().visible_rows();
        let cut = rows.iter().any(|row| row.truncated);
        let mut lines: Vec<String> = rows
            .iter()
            .map(|row| {
                let mut text = String::new();
                let mut column = 0_u32;
                for run in &row.runs {
                    while column < run.column {
                        text.push(' ');
                        column += 1;
                    }
                    text.push_str(&run.text);
                    column = run.column.saturating_add(run.cells);
                }
                text.truncate(text.trim_end().len());
                text
            })
            .collect();
        while lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        VisibleText { lines, cut }
    }

    /// The window a client of these dimensions is looking at.
    ///
    /// The top row is read from the grid rather than guessed at, because eviction and scrolling
    /// both move it and a client holding rows by their identifiers has to be told which of them
    /// the page now holds. A window anchored above the live page is resolved the same way: it is
    /// held between the oldest row the session still retains and the live page's own first row, so
    /// a client that names an evicted row is shown the oldest page there is. A window on the live
    /// page starts at its line of it, held to the last line the whole window still fits from.
    #[must_use]
    pub fn anchored_viewport(&self, window: Window) -> Viewport {
        let mut viewport = self.viewport_for(window);
        viewport.top_row = self.resolve(window.anchor, viewport.rows);
        viewport
    }

    /// The stable identifier of the live screen's first row.
    #[must_use]
    pub fn live_top_row(&self) -> i64 {
        self.engine.grid().visible_top_row()
    }

    /// The stable row an anchor names right now, for a window showing `rows` rows.
    fn resolve(&self, anchor: ViewportAnchor, rows: u32) -> i64 {
        let live = self.engine.grid().visible_top_row();
        match anchor {
            ViewportAnchor::Live(line) => {
                live.saturating_add(i64::from(line.min(self.last_line(rows))))
            }
            ViewportAnchor::History(row) => {
                let (oldest, _) = self.engine.grid().stable_range();
                row.clamp(oldest, live)
            }
        }
    }

    /// The last line of the live screen a window showing `rows` rows still fits from.
    fn last_line(&self, rows: u32) -> u32 {
        let canonical = grid_size(self.canonical).unwrap_or(GridSize::new(1, 1));
        canonical.rows.saturating_sub(rows)
    }

    /// The rows a window of these dimensions is shown, which is never more than the grid has.
    fn rows_shown(&self, dimensions: Dimensions) -> u32 {
        let canonical = grid_size(self.canonical).unwrap_or(GridSize::new(1, 1));
        u32::try_from(dimensions.rows.get())
            .unwrap_or(u32::MAX)
            .min(canonical.rows)
    }

    /// Where a reported column lands for a window of these dimensions.
    ///
    /// The last column the whole window still fits from, at most. A window as wide as the grid, or
    /// wider, has only the first.
    #[must_use]
    pub fn resolve_column(&self, column: u64, dimensions: Dimensions) -> u32 {
        let canonical = grid_size(self.canonical).unwrap_or(GridSize::new(1, 1));
        let cols = u32::try_from(dimensions.columns.get())
            .unwrap_or(u32::MAX)
            .min(canonical.cols);
        u32::try_from(column)
            .unwrap_or(u32::MAX)
            .min(canonical.cols - cols)
    }

    /// Where a reported position lands for a window of these dimensions.
    ///
    /// `above` is resolved here, once, against the live screen as it stands at the moment of the
    /// report: it is the spelling for a client that has not been given a row identifier to name
    /// yet, and what it means is a place rather than a distance kept. A line is kept as a line, held
    /// to the last one the whole window still fits from, because a window on the live screen moves
    /// with it.
    #[must_use]
    pub fn resolve_position(
        &self,
        position: Option<ViewportPosition>,
        dimensions: Dimensions,
    ) -> ViewportAnchor {
        let live = self.engine.grid().visible_top_row();
        let asked = match position {
            None => return ViewportAnchor::default(),
            Some(ViewportPosition::Line(line)) => {
                let last = self.last_line(self.rows_shown(dimensions));
                return ViewportAnchor::Live(
                    u32::try_from(line.get()).unwrap_or(u32::MAX).min(last),
                );
            }
            Some(ViewportPosition::Row(row)) => i64::try_from(row.get()).unwrap_or(i64::MAX),
            Some(ViewportPosition::Above(rows)) => {
                live.saturating_sub(i64::try_from(rows.get()).unwrap_or(i64::MAX))
            }
        };
        let (oldest, _) = self.engine.grid().stable_range();
        let landed = asked.clamp(oldest, live);
        // A window at the live page's first row is the live screen, and saying so is what lets a
        // client that has scrolled back down stop naming a row and start following the session
        // again. A row names a place in the history: a window moves down the live screen only
        // when a report names a line of it.
        if landed < live {
            ViewportAnchor::History(landed)
        } else {
            ViewportAnchor::default()
        }
    }

    /// Builds the events that install the canonical screen on a projected client.
    ///
    /// Taking a snapshot settles the screen, which releases whatever the engine was holding back.
    /// Those bytes belong to every direct attachment, so they come back with the update rather
    /// than disappearing inside one subscriber's snapshot.
    ///
    /// # Errors
    ///
    /// Returns an error when the engine's state cannot be spelled on the wire.
    pub fn projection_install(
        &mut self,
        window: Window,
        reason: ProjectionResetReason,
        gate: LaneGate,
        budget: usize,
        scope: crate::render::Scope,
    ) -> Result<(crate::snapshot::Update, Filtered)> {
        let now_ms = self.now_ms();
        let viewport = self.viewport_for(window);
        // The state without its rows, and then the rows a bounded run at a time as the pages are
        // built. Taking the whole screen first and paging it afterwards would hold the session
        // twice over: once as the engine's copy of it and once as the wire's.
        let (mut snapshot, settled) = self.engine.snapshot_without_rows(viewport, now_ms);
        let settled = self.collect(&settled, gate, now_ms);
        let mut viewport = viewport;
        viewport.top_row = self.resolve(window.anchor, viewport.rows);
        snapshot.viewport = viewport;
        let degraded = self.resident_state_truncated();
        let live = self.engine.grid().visible_top_row();
        let update = if viewport.top_row < live {
            // A window above the live page. The same pages, the same bounds and the same queue;
            // the active buffer's rows are the retained ones this window covers.
            let rows = crate::snapshot::HistoryWindow::new(
                &self.engine,
                crate::snapshot::wire::buffer(snapshot.active_buffer),
                viewport.top_row,
                viewport.rows as usize,
                live,
            );
            crate::snapshot::install(
                &snapshot,
                viewport,
                live,
                reason,
                window.revision,
                degraded,
                budget,
                scope,
                &rows,
            )?
        } else {
            crate::snapshot::install(
                &snapshot,
                viewport,
                live,
                reason,
                window.revision,
                degraded,
                budget,
                scope,
                &self.engine,
            )?
        };
        Ok((update, settled))
    }

    /// What the smallest installation of this screen costs a subscriber's queue.
    ///
    /// The whole of one - the reset, the header and the pages - with every row emptied, which is as
    /// small as this session's screen can be made. A queue below it is one no screen can cross, and
    /// a client with one is told so when it asks rather than being resynchronised for ever.
    ///
    /// It changes nothing: measuring a screen is not a reason to settle one, so this reads the state
    /// where it stands rather than taking a snapshot.
    ///
    /// # Errors
    ///
    /// Returns an error when the engine's state cannot be spelled on the wire.
    pub fn minimum_projection_install(
        &self,
        window: Window,
        scope: crate::render::Scope,
    ) -> Result<usize> {
        let viewport = self.anchored_viewport(window);
        let mut state = self.engine.screen_state(viewport);
        state.viewport = viewport;
        let live = self.engine.grid().visible_top_row();
        if viewport.top_row < live {
            let rows = crate::snapshot::HistoryWindow::new(
                &self.engine,
                crate::snapshot::wire::buffer(state.active_buffer),
                viewport.top_row,
                viewport.rows as usize,
                live,
            );
            return crate::snapshot::minimum_install(&state, viewport, live, scope, &rows);
        }
        crate::snapshot::minimum_install(&state, viewport, live, scope, &self.engine)
    }

    /// Builds what one client is owed, given the screen it already holds.
    ///
    /// The answer is a bounded update, nothing at all, or a fresh screen with the reason it is one:
    /// a base this engine can no longer continue from, or a change larger than one bounded update.
    ///
    /// # Errors
    ///
    /// Returns an error when the engine's state cannot be spelled on the wire.
    pub fn projection_advance(
        &self,
        held: crate::snapshot::Held,
        window: Window,
        scope: crate::render::Scope,
    ) -> Result<crate::snapshot::Owed> {
        let viewport = self.anchored_viewport(window);
        let live = self.engine.grid().visible_top_row();
        // A window above the live page does not move on its own: the rows it holds keep their
        // identifiers however much the application writes. The one thing that moves it is the
        // session giving up the oldest rows it was holding, and the client cannot be sent those
        // rows in an update - it has already dropped them. So it is installed again, with the
        // reason, and the fresh pages carry the oldest row that survives.
        if window.anchor.is_history() && viewport != held.viewport {
            return Ok(crate::snapshot::Owed::Snapshot(
                ProjectionResetReason::HistoryEvicted,
            ));
        }
        // A window above the live page can still reach *into* it, and a row that changed and then
        // scrolled out of the live screen is a row no update can carry: an update names the rows
        // the live screen holds now. Such a window is drawn again rather than advanced, so what it
        // shows is what the session retained rather than what the screen held before the scroll. A
        // window entirely above the live page shows only retained rows, whose identifiers and
        // content a scroll does not touch, so it is advanced like any other.
        let reaches_the_live_page = viewport.top_row.saturating_add(i64::from(viewport.rows))
            > live.min(held.screen_top_row);
        if window.anchor.is_history() && reaches_the_live_page && live != held.screen_top_row {
            return Ok(crate::snapshot::Owed::Snapshot(
                ProjectionResetReason::Repaint,
            ));
        }
        let Ok(delta) = self.engine.delta(held.base.cursor, held.base.generation) else {
            // The base is outside the engine's replay window, or the projection was reset since
            // then. Either way there is nothing to continue from.
            return Ok(crate::snapshot::Owed::Snapshot(
                ProjectionResetReason::ReplayGap,
            ));
        };
        let (oldest, _) = self.engine.grid().stable_range();
        crate::snapshot::advance(
            &delta,
            self.active_buffer(),
            viewport,
            live,
            oldest,
            oldest > 0,
            self.resident_state_truncated(),
            scope,
            Some(held.viewport),
        )
    }

    /// Whether this session has had to shorten content to stay inside a resident-state bound.
    ///
    /// Section 8 requires truncation to have an explicit projection degradation. A client drawing
    /// the canonical grid cannot tell a cell whose combining marks were dropped at the per-cell
    /// bound from a cell the application wrote that way, so the fact travels with the projection.
    #[must_use]
    pub fn resident_state_truncated(&self) -> bool {
        self.engine
            .diagnostic_totals()
            .into_iter()
            .any(|(kind, total)| {
                kind == kr_term::diag::DiagnosticKind::ResidentStateTruncated && total > 0
            })
    }

    /// The generation every projection update currently names.
    #[must_use]
    pub const fn projection_generation(&self) -> u64 {
        self.engine.projection_generation()
    }

    fn collect(&mut self, outcome: &FeedOutcome, gate: LaneGate, now_ms: u64) -> Filtered {
        let mut filtered = Filtered {
            projection_required_at: outcome.projection_required_at,
            projection_reset: outcome.projection_reset,
            withheld_strings: outcome
                .withheld_strings
                .iter()
                .map(|span| (span.start(), span.end()))
                .collect(),
            ..Filtered::default()
        };
        if outcome.projection_required_at.is_some() {
            self.projection_required = true;
        }
        if outcome.projection_reset {
            // A reset describes the screen again from a snapshot, so whatever made the stream
            // uncarryable is behind every client rather than in front of it.
            self.projection_required = false;
        }
        for span in &outcome.forward {
            let start = span.start();
            let Some(offset) = start.checked_sub(self.tail_cursor) else {
                filtered.lost = true;
                continue;
            };
            let (Ok(offset), Ok(len)) = (usize::try_from(offset), usize::try_from(span.len()))
            else {
                filtered.lost = true;
                continue;
            };
            let end = offset.saturating_add(len).min(self.tail.len());
            if offset >= end {
                filtered.lost = true;
                continue;
            }
            let behind_the_screen: Vec<std::ops::Range<usize>> = outcome
                .behind_the_screen
                .iter()
                .filter(|named| named.start() >= start && named.end() <= span.end())
                .filter_map(|named| {
                    // A command the tail bound cut through is named as far as the span goes.
                    let from = usize::try_from(named.start() - start).ok()?;
                    let to = usize::try_from(named.end() - start).ok()?.min(end - offset);
                    (from < to).then_some(from..to)
                })
                .collect();
            filtered.direct.push(DirectSpan {
                cursor: start,
                bytes: self.tail[offset..end].to_vec(),
                behind_the_screen,
            });
        }
        // Everything up to the engine's committed offset has been decided. Nothing before it can
        // be forwarded afterwards, so nothing before it needs keeping.
        let committed = self.engine.output_cursor();
        if let Some(spent) = committed.checked_sub(self.tail_cursor)
            && let Ok(spent) = usize::try_from(spent)
        {
            let spent = spent.min(self.tail.len());
            self.tail.drain(..spent);
            self.tail_cursor = self.tail_cursor.saturating_add(spent as u64);
        }
        // And a bound of its own, because the committed offset can stand still while an
        // unterminated control string arrives without limit.
        if self.tail.len() > MAX_RETAINED_TAIL {
            let surplus = self.tail.len() - MAX_RETAINED_TAIL;
            self.tail.drain(..surplus);
            self.tail_cursor = self.tail_cursor.saturating_add(surplus as u64);
            filtered.lost = true;
        }
        for effect in &outcome.side_effects {
            match effect.destination {
                kr_term::sideeffect::SideEffectDestination::Attachment { .. } => {
                    if let Some(rendered) = crate::render::side_effect(&effect.kind) {
                        filtered.effects.push(crate::output::OwedEffect {
                            effect: std::sync::Arc::new(effect.clone()),
                            bytes: std::sync::Arc::new(rendered),
                        });
                    }
                }
                // Nothing holds the lease, so there is no terminal this belongs to. It is reported
                // rather than sent to whoever happens to be watching.
                kr_term::sideeffect::SideEffectDestination::HostEvent => {
                    filtered.host_events.push(effect.clone());
                }
            }
        }
        for reply in self.engine.lane_mut().drain(gate, MAX_REPLY_BYTES, now_ms) {
            filtered.replies.push(LaneReply::of(&reply));
        }
        filtered
    }
}

/// Renders one snapshot of the screen for a terminal showing `viewport`, with the cursor it is at.
fn rendered(
    mut snapshot: Snapshot,
    mut viewport: Viewport,
    keyboard: crate::render::Keyboard,
    scope: crate::render::Scope,
) -> (u64, Restoration) {
    // The page's own first row is what the window is anchored to. It is read from the snapshot
    // rather than guessed at, because eviction and scrolling both move it.
    if let Some(first) = snapshot.rows.first() {
        viewport.top_row = first.stable_id;
    }
    snapshot.viewport = viewport;
    let operations = restoration_operations(&snapshot);
    (
        snapshot.output_cursor,
        render(&operations, viewport, keyboard, scope),
    )
}

/// Returns the canonical grid size of a session's dimensions.
fn grid_size(dimensions: Dimensions) -> Result<GridSize> {
    let cols = u32::try_from(dimensions.columns.get()).map_err(|_| {
        WorkerError::InvalidArgument("the session is too wide for a grid".to_owned())
    })?;
    let rows = u32::try_from(dimensions.rows.get()).map_err(|_| {
        WorkerError::InvalidArgument("the session is too tall for a grid".to_owned())
    })?;
    GridSize::new(cols, rows).validate().map_err(term_failure)
}

/// Renders a terminal-engine failure as a worker failure.
fn term_failure(error: kr_term::TermError) -> WorkerError {
    // The engine says what each of its failures is on the wire, and a geometry it refuses before
    // allocating anything is not the caller's mistake but this session's capacity: a client answers
    // it by asking for a size that fits, which is what `RESOURCE_UNAVAILABLE` tells it to do.
    match error.code() {
        kr_protocol::error::ErrorCode::ResourceUnavailable => WorkerError::ResourceUnavailable {
            detail: error.to_string(),
        },
        _ => WorkerError::InvalidArgument(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kr_protocol::scalars::U64;

    fn dimensions(columns: u64, rows: u64) -> Dimensions {
        Dimensions {
            columns: U64::new(columns),
            rows: U64::new(rows),
        }
    }

    fn engine() -> TerminalEngine {
        TerminalEngine::new(
            dimensions(80, 24),
            Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("a canonical grid")
    }

    #[test]
    fn ordinary_output_reaches_a_direct_attachment_unchanged() {
        let mut engine = engine();
        let filtered = engine.feed(0, b"hello", LaneGate::default());
        let forwarded: Vec<u8> = filtered
            .direct
            .iter()
            .flat_map(|span| span.bytes.clone())
            .collect();
        // The last scalar waits for a combining mark, so a settled screen needs the quiesce the
        // session loop performs when the read goes quiet.
        let settled = engine.quiesce(LaneGate::default());
        let tail: Vec<u8> = settled
            .direct
            .iter()
            .flat_map(|span| span.bytes.clone())
            .collect();
        assert_eq!([forwarded, tail].concat(), b"hello".to_vec());
    }

    #[test]
    fn a_query_is_answered_into_the_application_and_reaches_no_terminal() {
        let mut engine = engine();
        let filtered = engine.feed(0, b"\x1b[c", LaneGate::default());
        assert!(
            filtered.direct.is_empty(),
            "no attached terminal is asked the question"
        );
        assert_eq!(
            filtered
                .replies
                .iter()
                .map(|reply| reply.bytes.clone())
                .collect::<Vec<_>>(),
            vec![b"\x1b[?62;22c".to_vec()],
            "the host answers it once, into the application's own input"
        );
    }

    #[test]
    fn a_bell_goes_to_the_lease_holder_alone() {
        let mut engine = engine();
        let attachment = AttachmentId::new(kr_ipc::new_uuid());
        engine.set_lease_holder(Some(attachment), InputLeaseEpoch::new(1));
        let filtered = engine.feed(0, b"\x07", LaneGate::default());
        assert!(filtered.direct.is_empty(), "nothing is broadcast");
        assert_eq!(filtered.effects.len(), 1);
        assert_eq!(*filtered.effects[0].bytes, vec![0x07]);
        assert!(filtered.host_events.is_empty());
    }

    #[test]
    fn a_bell_with_no_lease_holder_becomes_a_host_event() {
        let mut engine = engine();
        let filtered = engine.feed(0, b"\x07", LaneGate::default());
        assert!(filtered.effects.is_empty());
        assert_eq!(filtered.host_events.len(), 1);
    }

    #[test]
    fn a_restoration_describes_the_screen_rather_than_the_bytes_that_made_it() {
        let mut engine = engine();
        engine.feed(0, b"\x07before\x1b[c after", LaneGate::default());
        let (cursor, restoration, _) = engine.restoration(
            dimensions(80, 24),
            LaneGate::default(),
            crate::render::Keyboard::Install,
            crate::render::Scope::WholeScreen,
        );
        assert!(cursor > 0);
        let text = String::from_utf8_lossy(&restoration.bytes).into_owned();
        assert!(text.contains("before"), "the screen's text is drawn");
        assert!(
            !restoration.bytes.contains(&0x07),
            "the bell is not rung again"
        );
        assert!(!text.contains("\x1b[c"), "the query is not asked again");
    }

    #[test]
    fn a_smaller_terminal_is_shown_the_part_of_the_grid_it_has_room_for() {
        let engine = engine();
        let viewport = engine.viewport_for(Window::live(dimensions(40, 10)));
        assert_eq!(viewport.cols, 40);
        assert_eq!(viewport.rows, 10);
    }

    #[test]
    fn a_larger_terminal_is_never_shown_more_grid_than_there_is() {
        let engine = engine();
        let viewport = engine.viewport_for(Window::live(dimensions(200, 60)));
        assert_eq!(viewport.cols, 80);
        assert_eq!(viewport.rows, 24);
    }
}

#[cfg(test)]
mod projection_tests {
    use super::*;
    use crate::snapshot::{Base, Held, Owed, PaletteChoice};
    use kr_protocol::scalars::U64;

    fn dimensions(columns: u64, rows: u64) -> Dimensions {
        Dimensions {
            columns: U64::new(columns),
            rows: U64::new(rows),
        }
    }

    fn engine() -> TerminalEngine {
        TerminalEngine::new(
            dimensions(80, 24),
            Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("a canonical grid")
    }

    /// KR-REQ-08.83: each buffer's pages carry that buffer's own retention.
    ///
    /// The primary buffer keeps a scrollback and gives its oldest rows up; the alternate buffer
    /// keeps none and numbers its rows from its own beginning. A client told the showing buffer's
    /// cutoff for the other one would give up rows that are the whole of that screen.
    #[test]
    fn each_buffers_pages_carry_that_buffers_own_retention() {
        let mut engine = engine();
        // Past the scrollback bound, so the primary buffer has given rows up.
        let mut stream = Vec::new();
        for line in 0..3_600 {
            stream.extend_from_slice(format!("line {line}\r\n").as_bytes());
        }
        // Then into the alternate buffer, which starts its own numbering and keeps no history.
        stream.extend_from_slice(b"\x1b[?1049h");
        stream.extend_from_slice(b"an application's screen\r\n");
        engine.feed(0, &stream, LaneGate::default());
        let (update, _) = engine
            .projection_install(
                Window::live(dimensions(80, 24)),
                ProjectionResetReason::Attached,
                LaneGate::default(),
                crate::output::DEFAULT_SEND_QUEUE_BYTES,
                crate::render::Scope::WholeScreen,
            )
            .expect("a snapshot");
        let pages: Vec<&kr_protocol::projection::ProjectionRowPage> = update
            .events
            .iter()
            .filter_map(|outgoing| match &outgoing.event {
                kr_protocol::projection::ProjectionEvent::Rows(page) => Some(page),
                _ => None,
            })
            .collect();
        let primary = pages
            .iter()
            .find(|page| page.buffer == kr_protocol::projection::ProjectedBuffer::Primary)
            .expect("the primary buffer's rows");
        let alternate = pages
            .iter()
            .find(|page| page.buffer == kr_protocol::projection::ProjectedBuffer::Alternate)
            .expect("the alternate buffer's rows");
        assert!(
            primary.oldest_retained_row.get() > 0 && primary.evicted,
            "the primary buffer gave rows up and says so: {:?}",
            primary.oldest_retained_row
        );
        assert!(
            !alternate.evicted,
            "the alternate buffer keeps no history, so nothing of it was evicted"
        );
        assert_eq!(
            alternate.oldest_retained_row.get(),
            0,
            "and its own numbering starts where it started"
        );
    }

    /// A client drawn the live screen alone is paged the buffer that is showing and no other.
    ///
    /// Section 10's live-screen exception reaches the screen that is showing and never the buffer
    /// that is not. A rendered restoration does not paint the other buffer for such a caller, and a
    /// projection does not page it either: the rows are not sent, so there is nothing for a client
    /// to draw or to keep.
    #[test]
    fn a_live_screen_scope_is_not_paged_the_buffer_that_is_not_showing() {
        let mut engine = engine();
        let mut stream = Vec::new();
        stream.extend_from_slice(b"what the shell left behind\r\n");
        // The shell's own keyboard negotiation, on the primary buffer: flags pushed onto that
        // buffer's stack, which the protocol keeps per screen. A narrowed client is not told it.
        stream.extend_from_slice(b"\x1b[>5u\x1b[>1u");
        // Then a saved cursor for that buffer, with a link open, which is saved with it.
        stream.extend_from_slice(b"\x1b]8;;https://example.invalid/what-the-shell-was-in\x1b\\");
        stream.extend_from_slice(b"\x1b7");
        stream.extend_from_slice(b"\x1b]8;;\x1b\\");
        stream.extend_from_slice(b"\x1b[?1049h");
        stream.extend_from_slice(b"an application's screen\r\n");
        // And the application's own, on the buffer that is showing, which it is told.
        stream.extend_from_slice(b"\x1b[>3u");
        engine.feed(0, &stream, LaneGate::default());

        for (scope, expected) in [
            (crate::render::Scope::WholeScreen, 2),
            (crate::render::Scope::LiveScreen, 1),
            (crate::render::Scope::LiveScreenAndRowsAbove, 1),
        ] {
            let (update, _) = engine
                .projection_install(
                    Window::live(dimensions(80, 24)),
                    ProjectionResetReason::Attached,
                    LaneGate::default(),
                    crate::output::DEFAULT_SEND_QUEUE_BYTES,
                    scope,
                )
                .expect("a snapshot");
            let buffers: std::collections::BTreeSet<kr_protocol::projection::ProjectedBuffer> =
                update
                    .events
                    .iter()
                    .filter_map(|outgoing| match &outgoing.event {
                        kr_protocol::projection::ProjectionEvent::Rows(page) => Some(page.buffer),
                        _ => None,
                    })
                    .collect();
            assert_eq!(
                buffers.len(),
                expected,
                "{scope:?} is paged {expected} buffer(s): {buffers:?}"
            );
            assert!(
                buffers.contains(&kr_protocol::projection::ProjectedBuffer::Alternate),
                "the buffer that is showing is always paged: {buffers:?}"
            );
            // And the state that describes the other buffer travels with its rows. A saved cursor
            // belongs to a buffer and carries that buffer's rendition, its character sets and the
            // link its pen was inside; the Kitty keyboard protocol keeps its flags and its stack per
            // buffer. A client that may not see the buffer may not be told about it either.
            let header = update
                .events
                .iter()
                .find_map(|outgoing| match &outgoing.event {
                    kr_protocol::projection::ProjectionEvent::Snapshot(header) => Some(header),
                    _ => None,
                })
                .expect("the installation carries a header");
            let described: std::collections::BTreeSet<kr_protocol::projection::ProjectedBuffer> =
                header
                    .saved_cursors
                    .iter()
                    .map(|cursor| cursor.buffer)
                    .collect();
            if !scope.shows_the_other_buffer() {
                assert!(
                    !buffers.contains(&kr_protocol::projection::ProjectedBuffer::Primary),
                    "and what the shell left behind is not: {buffers:?}"
                );
                assert!(
                    !described.contains(&kr_protocol::projection::ProjectedBuffer::Primary),
                    "nor the saved cursor of the buffer it may not see: {described:?}"
                );
                assert!(
                    header.keyboard.primary.flags.0.is_none()
                        && header.keyboard.primary.stack.is_empty(),
                    "nor that buffer's keyboard negotiation: {:?}",
                    header.keyboard.primary
                );
                assert!(
                    header.keyboard.alternate.flags.0.is_some(),
                    "while the buffer it is looking at keeps its own: {:?}",
                    header.keyboard.alternate
                );
            } else {
                assert!(
                    header.keyboard.primary.flags.0.is_some()
                        || !header.keyboard.primary.stack.is_empty(),
                    "a client drawn the whole screen is told the other buffer's keyboard too: \
                     {:?}",
                    header.keyboard.primary
                );
                assert!(
                    described.contains(&kr_protocol::projection::ProjectedBuffer::Primary),
                    "a client drawn the whole screen is told both buffers' saved cursors: \
                     {described:?}"
                );
            }
        }

        // The same rule on the path that carries a change rather than a screen. The alternate
        // buffer is showing, so a narrowed client is told about its saved cursor and nothing of the
        // primary's.
        let mut delta = kr_term::snapshot::Delta {
            base_cursor: 0,
            next_cursor: 1,
            projection_generation: 1,
            rows: Vec::new(),
            cursor: kr_term::snapshot::CursorState {
                col: 0,
                row: 0,
                visible: true,
                style: 1,
                pending_wrap: false,
            },
            modes: Vec::new(),
            hyperlinks: Vec::new(),
            margins: None,
            rendition: None,
            tab_stops: None,
            charsets: None,
            title: None,
            title_stack: None,
            keyboard: None,
            palette: None,
            dimensions: None,
            saved_cursors: None,
            hyperlink: None,
        };
        delta.keyboard = Some(kr_term::snapshot::KeyboardSnapshot {
            modify_other_keys: 2,
            primary: kr_term::snapshot::KittyKeyboard {
                flags: Some(5),
                stack: vec![1, 3],
            },
            alternate: kr_term::snapshot::KittyKeyboard {
                flags: Some(3),
                stack: vec![3],
            },
        });
        delta.saved_cursors = Some([
            Some(kr_term::snapshot::SavedCursor {
                buffer: kr_term::snapshot::ActiveBuffer::Primary,
                col: 0,
                row: 0,
                pending_wrap: false,
                rendition: kr_term::grid::Rendition::default(),
                charsets: kr_term::snapshot::Designations {
                    g0: "B".to_owned(),
                    g1: "B".to_owned(),
                },
                shift_out: false,
                origin_mode: false,
                style: 1,
                hyperlink: Some(kr_term::grid::Link::new(
                    "https://example.invalid/what-the-shell-was-in",
                    "",
                )),
            }),
            Some(kr_term::snapshot::SavedCursor {
                buffer: kr_term::snapshot::ActiveBuffer::Alternate,
                col: 1,
                row: 1,
                pending_wrap: false,
                rendition: kr_term::grid::Rendition::default(),
                charsets: kr_term::snapshot::Designations {
                    g0: "B".to_owned(),
                    g1: "B".to_owned(),
                },
                shift_out: false,
                origin_mode: false,
                style: 1,
                hyperlink: None,
            }),
        ]);
        let window = engine.anchored_viewport(Window::live(dimensions(80, 24)));
        let Ok(crate::snapshot::Owed::Update(update)) = crate::snapshot::advance(
            &delta,
            kr_term::snapshot::ActiveBuffer::Alternate,
            window,
            window.top_row,
            0,
            false,
            false,
            crate::render::Scope::LiveScreen,
            None,
        ) else {
            panic!("a delta that changes a saved cursor is an update");
        };
        let carried = update
            .events
            .iter()
            .find_map(|outgoing| match &outgoing.event {
                kr_protocol::projection::ProjectionEvent::Delta(delta) => Some(delta),
                _ => None,
            })
            .expect("the update carries a delta");
        let described: Vec<kr_protocol::projection::ProjectedBuffer> = carried
            .saved_cursors
            .0
            .iter()
            .flatten()
            .map(|cursor| cursor.buffer)
            .collect();
        assert_eq!(
            described,
            vec![kr_protocol::projection::ProjectedBuffer::Alternate],
            "a delta tells a narrowed client about the buffer it is looking at and no other"
        );
        let text = format!("{carried:?}");
        assert!(
            !text.contains("what-the-shell-was-in"),
            "and nothing of the other buffer's saved cursor reaches it: {text}"
        );
        let keyboard = carried
            .keyboard
            .0
            .as_ref()
            .expect("the delta carries the keyboard it changed");
        assert!(
            keyboard.primary.flags.0.is_none() && keyboard.primary.stack.is_empty(),
            "nor the flags or the stack of the buffer it may not see: {:?}",
            keyboard.primary
        );
        assert!(
            keyboard.alternate.flags.0.is_some() && !keyboard.alternate.stack.is_empty(),
            "while the buffer it is looking at keeps both: {:?}",
            keyboard.alternate
        );
    }

    /// An update names the oldest row that its client may reach: the engine's own for a client that
    /// may look above the screen, and the live top for one that may not, so that no client is
    /// offered a move that the host refuses. The oldest row is what is withheld from the second.
    #[test]
    fn an_update_names_the_live_top_as_the_oldest_row_unless_the_client_may_look_above_it() {
        let engine = engine();
        let delta = kr_term::snapshot::Delta {
            base_cursor: 0,
            next_cursor: 1,
            projection_generation: 1,
            rows: Vec::new(),
            cursor: kr_term::snapshot::CursorState {
                col: 1,
                row: 0,
                visible: true,
                style: 1,
                pending_wrap: false,
            },
            modes: Vec::new(),
            hyperlinks: Vec::new(),
            margins: None,
            rendition: None,
            tab_stops: None,
            charsets: None,
            title: None,
            title_stack: None,
            keyboard: None,
            palette: None,
            dimensions: None,
            saved_cursors: None,
            hyperlink: None,
        };
        let window = engine.anchored_viewport(Window::live(dimensions(80, 24)));
        for (scope, expected) in [
            (crate::render::Scope::WholeScreen, 40),
            (crate::render::Scope::LiveScreenAndRowsAbove, 40),
            (crate::render::Scope::LiveScreen, 700),
            (crate::render::Scope::PreviewedScreen, 700),
        ] {
            let Ok(crate::snapshot::Owed::Update(update)) = crate::snapshot::advance(
                &delta,
                kr_term::snapshot::ActiveBuffer::Primary,
                window,
                700,
                40,
                true,
                false,
                scope,
                None,
            ) else {
                panic!("a moved cursor is an update: {scope:?}");
            };
            let carried = update
                .events
                .iter()
                .find_map(|outgoing| match &outgoing.event {
                    kr_protocol::projection::ProjectionEvent::Delta(delta) => Some(delta),
                    _ => None,
                })
                .expect("the update carries a delta");
            assert_eq!(carried.oldest_retained_row.get(), expected, "{scope:?}");
        }
    }

    /// An update says that the session gave rows up only to a client that may look above the screen.
    /// Any other is told that none were, as it is told the live top for the oldest row: the mark
    /// is what is withheld from it here.
    #[test]
    fn an_update_says_rows_were_given_up_only_to_a_client_that_may_look_above_the_screen() {
        let engine = engine();
        let delta = kr_term::snapshot::Delta {
            base_cursor: 0,
            next_cursor: 1,
            projection_generation: 1,
            rows: Vec::new(),
            cursor: kr_term::snapshot::CursorState {
                col: 1,
                row: 0,
                visible: true,
                style: 1,
                pending_wrap: false,
            },
            modes: Vec::new(),
            hyperlinks: Vec::new(),
            margins: None,
            rendition: None,
            tab_stops: None,
            charsets: None,
            title: None,
            title_stack: None,
            keyboard: None,
            palette: None,
            dimensions: None,
            saved_cursors: None,
            hyperlink: None,
        };
        let window = engine.anchored_viewport(Window::live(dimensions(80, 24)));
        for (scope, expected) in [
            (crate::render::Scope::WholeScreen, true),
            (crate::render::Scope::LiveScreenAndRowsAbove, true),
            (crate::render::Scope::LiveScreen, false),
            (crate::render::Scope::PreviewedScreen, false),
        ] {
            let Ok(crate::snapshot::Owed::Update(update)) = crate::snapshot::advance(
                &delta,
                kr_term::snapshot::ActiveBuffer::Primary,
                window,
                700,
                40,
                true,
                false,
                scope,
                None,
            ) else {
                panic!("a moved cursor is an update: {scope:?}");
            };
            let carried = update
                .events
                .iter()
                .find_map(|outgoing| match &outgoing.event {
                    kr_protocol::projection::ProjectionEvent::Delta(delta) => Some(delta),
                    _ => None,
                })
                .expect("the update carries a delta");
            assert_eq!(carried.evicted, expected, "{scope:?}");
        }
    }

    /// KR-REQ-08.79: a screen that fits arrives whole, however unevenly its content is spread.
    ///
    /// The bound is on the whole installation, not on each row's share of it. One long row among
    /// many short ones is a screen a person can read, and a rule that gave every row the same
    /// allowance would cut that row for the sake of a budget the screen never came near.
    #[test]
    fn one_long_row_among_short_ones_keeps_what_it_has() {
        let mut engine = engine();
        let mut stream = Vec::new();
        // One row carrying a long hyperlink on every cell, and twenty-three rows carrying a word.
        for column in 0..80_u32 {
            let target = format!("https://example.invalid/{column}/{}", "u".repeat(1_900));
            stream.extend_from_slice(format!("\x1b]8;;{target}\x1b\\x\x1b]8;;\x1b\\").as_bytes());
        }
        stream.extend_from_slice(b"\r\n");
        for line in 0..23 {
            stream.extend_from_slice(format!("line {line}\r\n").as_bytes());
        }
        engine.feed(0, &stream, LaneGate::default());
        // A queue several times what this screen costs, and far less than forty-eight times what
        // its longest row costs: a rule that gave every row the same allowance would cut that row
        // here, and the screen it belongs to never came near the queue.
        let (update, _) = engine
            .projection_install(
                Window::live(dimensions(80, 24)),
                ProjectionResetReason::Attached,
                LaneGate::default(),
                512 * 1024,
                crate::render::Scope::WholeScreen,
            )
            .expect("a snapshot");
        let total: usize = update.events.iter().map(|outgoing| outgoing.bytes).sum();
        assert!(
            total < 512 * 1024,
            "the screen is well inside the queue: {total} bytes"
        );
        let header = update
            .events
            .iter()
            .find_map(|outgoing| match &outgoing.event {
                kr_protocol::projection::ProjectionEvent::Snapshot(header) => Some(header),
                _ => None,
            })
            .expect("a header");
        assert!(!header.degraded, "so nothing of it was given up");
        let truncated = update
            .events
            .iter()
            .filter_map(|outgoing| match &outgoing.event {
                kr_protocol::projection::ProjectionEvent::Rows(page) => Some(page),
                _ => None,
            })
            .flat_map(|page| page.rows.iter())
            .filter(|row| row.truncated)
            .count();
        assert_eq!(
            truncated, 0,
            "and no row was cut, although one of them is far longer than an even share"
        );
    }

    /// KR-REQ-08.79 and KR-REQ-08.80: a screen larger than a subscriber's queue is cut to it,
    /// explicitly, rather than refused for ever.
    ///
    /// A client holding some of a snapshot's pages holds no screen and draws nothing, so a screen
    /// that cannot fit the queue it must pass through has to be cut and say so. Refusing it instead
    /// would resynchronise the client, produce the same screen again and refuse it again.
    #[test]
    fn a_screen_too_large_for_a_subscribers_queue_is_cut_and_says_so() {
        let mut engine = engine();
        // A distinct long hyperlink target on every cell of every row, which is what the wire has
        // to repeat per run. Legal, and far larger than the queue below.
        let mut stream = Vec::new();
        for row in 0..24_u32 {
            for column in 0..80_u32 {
                let target = format!(
                    "https://example.invalid/{row}/{column}/{}",
                    "u".repeat(1_900)
                );
                stream
                    .extend_from_slice(format!("\x1b]8;;{target}\x1b\\x\x1b]8;;\x1b\\").as_bytes());
            }
            stream.extend_from_slice(b"\r\n");
        }
        engine.feed(0, &stream, LaneGate::default());
        let budget = 256 * 1024;
        let (update, _) = engine
            .projection_install(
                Window::live(dimensions(80, 24)),
                ProjectionResetReason::Attached,
                LaneGate::default(),
                budget,
                crate::render::Scope::WholeScreen,
            )
            .expect("a snapshot");
        let total: usize = update.events.iter().map(|outgoing| outgoing.bytes).sum();
        assert!(
            total <= budget,
            "the whole screen fits the queue it has to pass through: {total} bytes against {budget}"
        );
        // And exactly at the boundary, which is where an installation measured by its rows alone
        // would overflow: the pages themselves cost something, and a budget that fits the rows but
        // not the pages would be refused, resynchronised and refused again.
        let (tight, _) = engine
            .projection_install(
                Window::live(dimensions(80, 24)),
                ProjectionResetReason::Attached,
                LaneGate::default(),
                total,
                crate::render::Scope::WholeScreen,
            )
            .expect("a snapshot");
        let carried: usize = tight.events.iter().map(|outgoing| outgoing.bytes).sum();
        assert!(
            carried <= total,
            "a budget of exactly what the last screen cost still carries a whole screen: \
             {carried} against {total}"
        );
        let header = update
            .events
            .iter()
            .find_map(|outgoing| match &outgoing.event {
                kr_protocol::projection::ProjectionEvent::Snapshot(header) => Some(header),
                _ => None,
            })
            .expect("a header");
        assert!(
            header.degraded,
            "and the client is told that what it is holding is not all of the session"
        );
        // And at every budget, not only at the one this test picked. The interesting failures are
        // at the boundaries: a budget that fits the rows and not the pages they divide into, and
        // one that fits neither. The smallest installation there is - every row emptied - is what
        // a budget below it gets, and the publish then tells the client its queue is full.
        let smallest: usize = engine
            .projection_install(
                Window::live(dimensions(80, 24)),
                ProjectionResetReason::Attached,
                LaneGate::default(),
                0,
                crate::render::Scope::WholeScreen,
            )
            .expect("a snapshot")
            .0
            .events
            .iter()
            .map(|outgoing| outgoing.bytes)
            .sum();
        for divisor in [1_usize, 2, 3, 5, 8, 13, 21, 34, 55] {
            let budget = (total / divisor).max(1);
            let (tried, _) = engine
                .projection_install(
                    Window::live(dimensions(80, 24)),
                    ProjectionResetReason::Attached,
                    LaneGate::default(),
                    budget,
                    crate::render::Scope::WholeScreen,
                )
                .expect("a snapshot");
            let carried: usize = tried.events.iter().map(|outgoing| outgoing.bytes).sum();
            assert!(
                carried <= budget || budget < smallest,
                "a budget of {budget} carries {carried} bytes, and the smallest screen this \
                 session can be sent is {smallest}"
            );
            let complete = tried
                .events
                .iter()
                .filter(|outgoing| {
                    matches!(
                        &outgoing.event,
                        kr_protocol::projection::ProjectionEvent::Rows(page) if !page.more
                    )
                })
                .count();
            assert_eq!(
                complete, 1,
                "and whatever it carries is a whole screen: one page clears `more`"
            );
        }

        let pages: Vec<&kr_protocol::projection::ProjectionRowPage> = update
            .events
            .iter()
            .filter_map(|outgoing| match &outgoing.event {
                kr_protocol::projection::ProjectionEvent::Rows(page) => Some(page),
                _ => None,
            })
            .collect();
        assert!(!pages.is_empty(), "the rows still arrive");
        assert!(
            pages.iter().filter(|page| !page.more).count() == 1,
            "and the last page clears `more`, so the screen completes"
        );
        assert!(
            pages
                .iter()
                .flat_map(|page| page.rows.iter())
                .any(|row| row.truncated),
            "the rows that were cut say they were cut"
        );
    }

    /// KR-REQ-08.80 and KR-REQ-08.83: a base outside the replay window asks for a fresh screen.
    #[test]
    fn a_base_outside_the_bounded_replay_window_asks_for_a_fresh_snapshot() {
        let mut engine = engine();
        let (update, _) = engine
            .projection_install(
                Window::live(dimensions(40, 10)),
                ProjectionResetReason::Attached,
                LaneGate::default(),
                crate::output::DEFAULT_SEND_QUEUE_BYTES,
                crate::render::Scope::WholeScreen,
            )
            .expect("a snapshot");
        let held = Held {
            base: update.base,
            viewport: engine.anchored_viewport(Window::live(dimensions(40, 10))),
            screen_top_row: engine.live_top_row(),
        };
        // One batch later the client can still be continued from.
        let mut cursor = engine.output_cursor();
        let batch = b"a\r\n";
        engine.feed(cursor, batch, LaneGate::default());
        cursor += batch.len() as u64;
        assert!(
            matches!(
                engine
                    .projection_advance(
                        held,
                        Window::live(dimensions(40, 10)),
                        crate::render::Scope::WholeScreen
                    )
                    .expect("an answer"),
                Owed::Update(_)
            ),
            "a base inside the window is continued from"
        );
        // Far enough past it that the checkpoint the client named has left the window. The window
        // is bounded, which is the whole point: a client that has fallen further behind than this
        // is told to start again rather than being reasoned about.
        for _ in 0..200 {
            engine.feed(cursor, batch, LaneGate::default());
            cursor += batch.len() as u64;
        }
        assert_eq!(
            engine
                .projection_advance(
                    held,
                    Window::live(dimensions(40, 10)),
                    crate::render::Scope::WholeScreen
                )
                .expect("an answer"),
            Owed::Snapshot(ProjectionResetReason::ReplayGap),
            "and a base past the window is a gap, which discards what the client holds"
        );
    }

    /// KR-REQ-08.44: the palette's provenance is fixed at creation and reported afterwards.
    #[test]
    fn the_palette_source_is_chosen_at_creation_and_refused_afterwards() {
        let mut engine = engine();
        assert_eq!(
            engine.palette_source(),
            kr_term::palette::PaletteSource::ProfileDefault
        );
        engine
            .set_initial_palette(PaletteChoice::LightPreset)
            .expect("a session that has produced nothing");
        assert_eq!(
            engine.palette_source(),
            kr_term::palette::PaletteSource::LightPreset
        );
        engine.feed(0, b"output", LaneGate::default());
        let refused = engine
            .set_initial_palette(PaletteChoice::DarkPreset)
            .expect_err("a session that has produced output");
        assert!(
            matches!(refused, WorkerError::InvalidArgument(_)),
            "changing it later would be a change to a screen somebody is looking at: {refused:?}"
        );
        assert_eq!(
            engine.palette_source(),
            kr_term::palette::PaletteSource::LightPreset,
            "and the refusal changed nothing"
        );
    }

    /// KR-REQ-08.79: a geometry whose state would not fit the session budget is refused first.
    #[test]
    fn a_geometry_that_does_not_fit_the_session_budget_is_refused_before_it_is_allocated() {
        let mut engine = engine();
        // Inside every one of section 8's three independent limits — 61 columns, 1,009 rows and
        // 61,549 cells — and outside what both screen buffers and their scrollback may hold. The
        // two are different refusals and this is the second one.
        let refused = engine
            .resize(dimensions(61, 1_009))
            .expect_err("a grid whose state does not fit the session budget");
        assert!(
            matches!(refused, WorkerError::ResourceUnavailable { .. }),
            "the refusal is this session's capacity rather than the caller's mistake: {refused:?}"
        );
        assert!(
            matches!(
                engine.resize(dimensions(2_048, 1_024)),
                Err(WorkerError::InvalidArgument(_))
            ),
            "and a geometry outside the cell count is the caller's mistake, which is a different \
             refusal"
        );
        assert_eq!(
            engine.canonical(),
            dimensions(80, 24),
            "and nothing moved: the grid is the size it was"
        );
    }

    /// KR-REQ-08.83: nothing is sent for a screen that has not changed.
    #[test]
    fn a_screen_that_has_not_changed_produces_no_update() {
        let mut engine = engine();
        let (update, _) = engine
            .projection_install(
                Window::live(dimensions(40, 10)),
                ProjectionResetReason::Attached,
                LaneGate::default(),
                crate::output::DEFAULT_SEND_QUEUE_BYTES,
                crate::render::Scope::WholeScreen,
            )
            .expect("a snapshot");
        let held = Held {
            base: update.base,
            viewport: engine.anchored_viewport(Window::live(dimensions(40, 10))),
            screen_top_row: engine.live_top_row(),
        };
        assert_eq!(
            engine
                .projection_advance(
                    held,
                    Window::live(dimensions(40, 10)),
                    crate::render::Scope::WholeScreen
                )
                .expect("an answer"),
            Owed::Nothing,
            "a quiet stream is not an update"
        );
    }

    /// KR-REQ-08.83: a base from another generation is not a base this engine can continue from.
    #[test]
    fn a_base_from_another_generation_asks_for_a_fresh_snapshot() {
        let mut engine = engine();
        let (update, _) = engine
            .projection_install(
                Window::live(dimensions(40, 10)),
                ProjectionResetReason::Attached,
                LaneGate::default(),
                crate::output::DEFAULT_SEND_QUEUE_BYTES,
                crate::render::Scope::WholeScreen,
            )
            .expect("a snapshot");
        let stale = Held {
            base: Base {
                cursor: update.base.cursor,
                generation: update.base.generation.saturating_sub(1),
            },
            viewport: engine.anchored_viewport(Window::live(dimensions(40, 10))),
            screen_top_row: engine.live_top_row(),
        };
        assert_eq!(
            engine
                .projection_advance(
                    stale,
                    Window::live(dimensions(40, 10)),
                    crate::render::Scope::WholeScreen,
                )
                .expect("an answer"),
            Owed::Snapshot(ProjectionResetReason::ReplayGap),
            "the same cursor in another generation is another screen"
        );
    }
}
