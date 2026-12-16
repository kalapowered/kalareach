//! The input domain: everything a keystroke, and the recogniser's timer, touch.
//!
//! A keystroke has one rule to keep, section 27's: a lone Escape and every partial paste prefix are
//! held no longer than the recogniser's deadline, measured from the write's arrival. Whatever the
//! session is busy with, a journalled mutation's commits, a pass of maintenance, a read of the
//! history, the application is waiting for that key. So the state that decides what becomes of a
//! keystroke does not live in the session. It lives here, behind a lock of its own that nothing
//! holds across a disk call, and the session reaches it the way everything else does.
//!
//! What is in it: the recogniser, with the prefix it holds and the deadlines of the authority
//! behind that prefix; the input lease with its epoch; the queue of what is on its way to the
//! terminal and the accounting for it; the root editor's fence machine with the batches it holds;
//! the lifecycle's answer to whether input is accepted; the capabilities each attachment was
//! granted and which of them were granted under a grant; and the places the terminal's writer
//! shares with all of it. The fields are in [`InputDomain`] and nowhere else, so the compiler sends
//! every access through the lock.
//!
//! # Lock order
//!
//! The dispatch barrier, then the session, then the authority lock, then this, then the terminal
//! writer's gate. The session may be held while this is taken; this is never held while the session
//! is taken. Nothing is done under this lock that waits: no disk call, no journal or ledger commit,
//! no process call, no `await`, and no wait for another lock except these, each held for an instant
//! by a holder that takes nothing else: the writer's gate (one non-blocking write) and the input
//! lane's queue mutex. The one exception is the input lane's bind (`service/input_lane.rs`): it holds the authority
//! lock and then this and, inside its hold, waits for the connection registry and the parent's
//! attachment list; those two come after this in the order, and nothing that holds either takes
//! this, the session or the authority lock. The record of an owed revision (`owe_fence`) holds the
//! authority lock and then takes this, as the bind does. The launch view never holds this and a
//! connection's attachment list together: it builds what this gives in one hold, lets it go, and
//! then asks the list. A connection's attachment list may be taken with this let go, as a
//! keystroke does before it takes this. The notice that the view moved is a `watch` sender, and it
//! is sent after this lock is let go: the hold that changed what the view reads decides, under the
//! lock, that a notice is owed, and the guard sends it once its fields have ended, with the lock
//! released and the hold's span stamped. The value is `()`: a receiver learns that the version
//! moved and reads the view from the domain in a hold of its own, and no receiver borrows the
//! value, so a notice that comes late or twice costs a read and puts no older value over a newer
//! one.
//!
//! # What waits for the session
//!
//! Some steps the root editor's machine asks for need the session: an `editor_busy` event for an
//! attachment's subscription, the removal of an attachment, the interrupt of the foreground
//! process group, and the answer to a command hook. `InputDomain::apply_effects` carries out
//! every other step in the machine's order and hands these back, with whatever the machine ordered
//! after one of them (an `editor_busy` event holds nothing back, because it only tells a
//! subscriber what happened), for the session to carry out with this lock let go.
//!
//! What a keystroke or the timer leaves for the session is only ever an `editor_busy` event. It
//! waits in the domain until the next stimulus the session applies, which hands it back in front of
//! its own steps in the same hold, or until the pump takes it, so the events a subscriber is told
//! are told in the order the machine produced them.
//!
//! # The connection
//!
//! A keystroke reaches the domain on the connection it was sent on, and that connection's loop can
//! be busy with an earlier request of the same client: a mutation's commits, or a read waiting for
//! the session. A keystroke is served from the domain and from the few facts of the connection it
//! reads, which the connection keeps apart from the rest of its state, so while such a request runs
//! on a local client's connection, or on the link the control daemon holds for a paired device, a
//! task beside it reads the connection ahead and serves the keystrokes it finds. The task serves a
//! keystroke ahead of a read and of a resize, a transfer of the size, a change of what an
//! attachment claims and a viewport report, and of nothing else; the daemon's other links carry
//! its own housekeeping and no keystrokes, and have no such task. Taking the domain is all it does,
//! in the order above.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use kr_protocol::attachment::AttachmentCapability;
use kr_protocol::envelope::{ControlEvent, ControlFrame, Outcome, Response};
use kr_protocol::ids::{AttachmentId, AuthorityRevision, ConnectionId, InputLeaseEpoch, SessionId};
use kr_protocol::input::{InputBarrier, InputLeaseState};
use kr_protocol::local::{InputLaneReady, LaneCredit, LaneEnded, LaneLaunch, LaneWindow};
use kr_protocol::scalars::{CanonicalSet, Nullable, U64};
use kr_protocol::session::{ApplicationState, SessionState};
use kr_shell_integration::contract::fence::{LaunchStanding, LeaseView};
use kr_shell_integration::contract::requests::LaunchTransactionId;
use kr_term::win32::{Fidelity, KeyRecord, Keyboard, Refused};

use crate::error::{Result, WorkerError};
use crate::fence::{Effects, FenceDriver, FenceFrame, Outbound, Step, TakeoverReceipt};
use crate::input::{InputLease, LeaseRefusal, PasteFramer, TakeoverFraming};
use crate::input_lane::{BoundLane, Lane, LaneFrame, LaneId, LaneQueue, Window};
use crate::input_room::{
    Carried, ClaimGuard, Cost, Delivered, InputRoom, LANE_WINDOW, Ledger, Outstanding, ROOM,
    Settled, admit,
};
use crate::paste_path::PastePath;
use crate::session::{
    FenceOutcome, GrantedBy, InputAccepted, InputAuthority, InputBatch, Interrupted, LeaseEnded,
    MAX_PENDING_REPLY_BYTES, MAX_PENDING_REPLY_FRAMES, MAX_QUEUED_INPUT_BYTES,
    MAX_QUEUED_INPUT_FRAMES, PasteTransition,
};
use crate::trace::Acquisition;
use kr_protocol::paste::PasteReason;
use kr_term::lane::DrainBudget;

/// What a release, a detach or a launch is refused with when the typing its position names has not
/// all been accepted. The control daemon refuses with the same words when its own record of the
/// stream shows it, before it forwards.
pub const POSITION_NOT_REACHED: &str = "The typing before this request has not all arrived.";

/// What a release or a detach is refused with when its position names the typing of another
/// attachment than its own. The control daemon refuses with the same words, before it forwards.
pub const POSITION_NAMES_ANOTHER: &str =
    "The typing that this request follows belongs to another attachment.";

/// What a detach that names no attachment and carries a position is refused with by the control
/// daemon when its worker does not serve the input lane: only a worker resolves the capability of a
/// line, so the daemon cannot say whose typing the position follows. A worker that serves the lane
/// resolves the capability itself and does not say this.
pub const POSITION_NEEDS_ATTACHMENT: &str =
    "A detach that follows typing must name the attachment it detaches.";

/// One entry in a session's queue for the pseudo-terminal.
#[derive(Debug)]
pub(crate) enum Queued {
    /// A batch for the writer, with what it owes and what guards it.
    Batch(Carried),
    /// A fence published to the bridge at this point.
    ///
    /// What is queued behind it waits until the bridge's writer has written the fence, or until the
    /// connection it was handed to has ended and the session has recorded the loss.
    Fence(FenceFrame),
}

/// The lock a session's input domain sits behind, and what wakes the pump that serves it.
#[derive(Debug)]
pub struct InputShared {
    domain: Mutex<InputDomain>,
    /// Woken when something is owed that only the session can do: a reply the gate now lets out,
    /// room that comes back for a reply that waits for it, or a step the root editor's machine
    /// asked for that needs the session. The writer wakes it too, through the room.
    pump: Arc<tokio::sync::Notify>,
    /// What the worker holds for the terminal, which the pump reads without the domain's lock.
    room: Arc<InputRoom>,
    /// Woken after each hold that changed what the launch view reads, with the lock let go. It
    /// carries no value.
    views: tokio::sync::watch::Sender<()>,
    /// How many times a read of the launch view found the domain held and waited for it.
    #[cfg(feature = "testing")]
    view_waits: AtomicUsize,
    /// Where the pump's timer says it has ended, and what lets the pump go on.
    #[cfg(feature = "testing")]
    pump_timer: Mutex<
        Option<(
            tokio::sync::oneshot::Sender<()>,
            tokio::sync::oneshot::Receiver<()>,
        )>,
    >,
}

impl InputShared {
    /// Wraps a domain.
    pub(crate) fn new(domain: InputDomain) -> Arc<Self> {
        Arc::new(Self {
            pump: domain.writer.room.pump(),
            room: Arc::clone(&domain.writer.room),
            views: tokio::sync::watch::Sender::new(()),
            domain: Mutex::new(domain),
            #[cfg(feature = "testing")]
            view_waits: AtomicUsize::new(0),
            #[cfg(feature = "testing")]
            pump_timer: Mutex::default(),
        })
    }

    /// Takes the input domain.
    ///
    /// # Panics
    ///
    /// Panics when an earlier holder panicked, which means the state can no longer be trusted.
    pub fn lock(&self) -> InputGuard<'_> {
        // The lock is not re-entrant: a thread that takes it again while it holds it waits for
        // itself for ever. In a build that checks, that is a panic that names the mistake.
        #[cfg(debug_assertions)]
        assert!(
            HELD.with(std::cell::Cell::get) == 0,
            "the input domain was taken by a thread that already holds it"
        );
        InputGuard::new(
            self.domain
                .lock()
                .expect("the input domain is not poisoned"),
            &self.views,
        )
    }

    /// Takes the input domain as [`Self::lock`] does and gives the guard the span of the hold.
    ///
    /// The span records that the lock was held when this returns, and ends at the instant the lock
    /// is let go: after the work of the hold, and before the notice that the view moved is sent.
    /// Everything another thread can wait for therefore lies inside the span, and the notice,
    /// which waits for nobody, lies outside it.
    pub(crate) fn lock_traced<'a>(&'a self, mut span: Acquisition<'a>) -> InputGuard<'a> {
        let mut guard = self.lock();
        span.held();
        guard.trace.0 = Some(span);
        guard
    }

    /// Takes the input domain to read the launch view. Where this host's own tests are built in,
    /// it counts each time it found the domain held, which is how a test knows that a read is
    /// about to wait for it.
    pub(crate) fn lock_for_view(&self) -> InputGuard<'_> {
        #[cfg(feature = "testing")]
        if let Err(std::sync::TryLockError::WouldBlock) = self.domain.try_lock() {
            self.view_waits.fetch_add(1, Ordering::SeqCst);
        }
        self.lock()
    }

    /// Returns how many times a read of the launch view found the domain held and waited for it,
    /// for this host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn view_waits(&self) -> usize {
        self.view_waits.load(Ordering::SeqCst)
    }

    /// A receiver that is woken after each hold that changed what the launch view reads.
    ///
    /// Nothing reads the value: the receiver learns that the view moved and takes the domain to
    /// read what it moved to.
    #[must_use]
    pub fn views(&self) -> tokio::sync::watch::Receiver<()> {
        self.views.subscribe()
    }

    /// Returns the lifecycle state when the domain is free to be looked at, for a `Debug` that
    /// must not wait for it.
    #[must_use]
    pub fn try_state(&self) -> Option<SessionState> {
        self.domain.try_lock().ok().map(|domain| domain.state())
    }

    /// Returns what the terminal's writer has written to the pseudo-terminal, for this host's own
    /// tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn terminal_writes(&self) -> Vec<crate::testing::TerminalWrite> {
        let writes = Arc::clone(&self.lock().writer().terminal_writes);
        writes.all()
    }

    /// Returns how many batches of a lease's keys have entered the queue for the terminal, for
    /// this host's own tests: a key that was accepted counts whether or not it was written.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn lease_batches_queued(&self) -> u64 {
        let writes = Arc::clone(&self.lock().writer().terminal_writes);
        writes.lease_batches_queued()
    }

    /// Makes the terminal refuse every write from now on, so that its writer ends, for this host's
    /// own tests.
    #[cfg(feature = "testing")]
    pub fn fail_terminal_writes(&self) {
        let writes = Arc::clone(&self.lock().writer().terminal_writes);
        writes.fail_from_now_on();
    }

    /// Returns the stop the terminal's writer stands in when it has taken a batch, for this host's
    /// own tests.
    ///
    /// A writer that is held takes nothing from the queue behind it, which is the one way to fill
    /// the queue for certain: an application that merely stops reading still leaves room in the
    /// terminal's own input queue, and how much differs between platforms.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn writer_hold(&self) -> Arc<crate::testing::Stall> {
        Arc::clone(&self.lock().writer().writer_hold)
    }

    /// Returns the stop the pump stands in once it has read the room for the answers that wait in
    /// the lane, and before it says whether answers still wait, for this host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn pump_hold(&self) -> Arc<crate::testing::Stall> {
        Arc::clone(&self.lock().writer().pump_hold)
    }

    /// Returns the stop the terminal's writer stands in when it has dropped a batch and told the
    /// session, before it ends the application's open paste, for this host's own tests.
    ///
    /// It is the one place where the end of the lease that was dropped can come before the paste's
    /// end, which in a running worker is a matter of which of two threads is first.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn drop_hold(&self) -> Arc<crate::testing::Stall> {
        Arc::clone(&self.lock().writer().drop_hold)
    }

    /// Asks the pump to take the session and do what is owed.
    pub fn wake_pump(&self) {
        self.pump.notify_one();
    }

    /// Stops the pump the next time its timer ends, for this host's own tests.
    ///
    /// Returns the end that says the timer has ended, which is before the pump reads the lane's
    /// clock again, and the end that lets the pump go on. The stop fires once.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn pause_the_pump_at_its_timer(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (arrived, watch) = tokio::sync::oneshot::channel();
        let (release, go) = tokio::sync::oneshot::channel();
        *self
            .pump_timer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((arrived, go));
        (watch, release)
    }

    /// Waits at the stop the pump's timer takes when it ends, where one is armed.
    #[cfg(feature = "testing")]
    async fn at_pump_timer(&self) {
        let armed = self
            .pump_timer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some((arrived, go)) = armed {
            let _ = arrived.send(());
            let _ = go.await;
        }
    }

    /// Waits until the pump is asked for, or until the lane's clock has passed the deadline of the
    /// first answer that waits in the lane.
    ///
    /// An answer that waits, whether for room or behind a closed gate, is dropped when the pump
    /// next drains the lane, and when no room comes back and nothing else happens that is never,
    /// so the pump asks itself once the lane's clock has passed the answer's deadline. The lane
    /// drops an answer at a reading later than its deadline, and the timer here runs on another
    /// clock, so a timer that ends is only a reason to read the lane's clock again: the wait goes
    /// on, a step at a time, until that clock reads later than the deadline.
    ///
    /// Nothing here remembers a deadline it has woken for. A pass at a reading later than the
    /// deadline removes every answer that has it, and the deadline the pass publishes afterwards
    /// is later than that reading, so the same deadline is never asked for twice and a deadline
    /// that stays published is always one the lane's clock has not yet passed.
    pub(crate) async fn pump_asked(&self, lane_clock: &dyn kr_ipc::clock::SharedClock) {
        loop {
            let Some(at_ms) = self.room.reply_expiry() else {
                self.pump.notified().await;
                return;
            };
            let now_ms = lane_clock.boot_elapsed_ms();
            if now_ms > at_ms {
                return;
            }
            // The lane's clock reads the deadline or an earlier moment, and reads later than it
            // one millisecond on at the soonest.
            let wait = std::time::Duration::from_millis(at_ms - now_ms + 1);
            tokio::select! {
                () = self.pump.notified() => return,
                () = tokio::time::sleep(wait) => {}
            }
            #[cfg(feature = "testing")]
            self.at_pump_timer().await;
        }
    }
}

#[cfg(debug_assertions)]
thread_local! {
    /// How many times this thread holds an input domain.
    static HELD: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Fails in a debug build when this thread holds an input domain.
///
/// The domain is never held across a disk call, a journal, spool, question or ledger commit, a
/// process call or a wait, and the session is never taken while it is held. The places that begin
/// one of those call this first, so a change that breaks the rule fails where it is made and not
/// as a keystroke that is late on a machine with a busy disk.
#[cfg(debug_assertions)]
pub fn assert_not_held(what: &str) {
    assert!(
        HELD.with(std::cell::Cell::get) == 0,
        "{what} was begun with the input domain held, which a keystroke would wait behind"
    );
}

/// The same, in a build that does not check.
#[cfg(not(debug_assertions))]
pub const fn assert_not_held(_what: &str) {}

/// The span of a hold, which ends where the lock was let go.
#[derive(Debug)]
struct Span<'a>(Option<Acquisition<'a>>);

impl Drop for Span<'_> {
    fn drop(&mut self) {
        if let Some(span) = self.0.take() {
            span.end();
        }
        #[cfg(test)]
        probe::at("stamp");
    }
}

/// The notice that what the launch view reads has moved: owed by the hold that moved it, and sent
/// when the lock is no longer held.
#[derive(Debug)]
struct ViewNotice<'a> {
    views: &'a tokio::sync::watch::Sender<()>,
    owed: bool,
}

impl ViewNotice<'_> {
    /// Wakes the watch. The value is `()`: the version is the whole message.
    fn send(&mut self) {
        #[cfg(test)]
        probe::at("wake");
        self.views.send_replace(());
        self.owed = false;
    }
}

impl Drop for ViewNotice<'_> {
    fn drop(&mut self) {
        if self.owed && !std::thread::panicking() {
            self.send();
        }
    }
}

/// What a test sees at the two turns that follow the lock's release.
#[cfg(test)]
mod probe {
    use std::cell::RefCell;

    type Probe = Box<dyn Fn(&'static str)>;

    thread_local! {
        static PROBE: RefCell<Option<Probe>> = const { RefCell::new(None) };
    }

    /// Calls the probe of this thread, if it has one, at the named turn.
    pub(super) fn at(turn: &'static str) {
        PROBE.with(|probe| {
            if let Some(probe) = probe.borrow().as_ref() {
                probe(turn);
            }
        });
    }

    /// Sets the probe of this thread, or takes it away.
    pub(super) fn set(probe: Option<Probe>) {
        PROBE.with(|slot| *slot.borrow_mut() = probe);
    }
}

/// The input domain, taken.
///
/// After [`Drop::drop`] has run the work of the hold, the fields end in the order they are
/// declared, and the order is the design: the lock is let go first, then the span of the hold is
/// stamped, then the notice that the view moved is sent. The span therefore ends at the last
/// instant another thread can wait for, and the notice, which nobody waits for, comes after it
/// with nothing held. Do not reorder the three.
#[derive(Debug)]
pub struct InputGuard<'a> {
    guard: MutexGuard<'a, InputDomain>,
    /// The span of the hold, where the site that took it gave one to be stamped.
    trace: Span<'a>,
    /// The notice, owed when the hold changed what the launch view reads.
    notice: ViewNotice<'a>,
    /// Whether the hold took the domain mutably, which is the only way it can change what the
    /// launch view reads.
    mutated: bool,
}

impl<'a> InputGuard<'a> {
    fn new(guard: MutexGuard<'a, InputDomain>, views: &'a tokio::sync::watch::Sender<()>) -> Self {
        #[cfg(debug_assertions)]
        HELD.with(|held| held.set(held.get() + 1));
        Self {
            guard,
            trace: Span(None),
            notice: ViewNotice { views, owed: false },
            mutated: false,
        }
    }

    /// Adds the recogniser's deadline, as an instant, to the span of the hold.
    pub(crate) fn note_deadline(&mut self, deadline: Option<Instant>) {
        if let Some(span) = self.trace.0.as_mut() {
            span.deadline(deadline);
        }
    }
}

impl Drop for InputGuard<'_> {
    /// The end of every hold tops the window up when a count fell since the last top-up: a guard
    /// or a debt that dropped inside the hold took no lock, and this is where its request is
    /// carried out.
    fn drop(&mut self) {
        // An epoch that ended in this hold is told to its lane before the hold ends, with what
        // the sites that ended it counted, unless the site keeps it open for a count that the
        // next hold completes.
        self.guard.settle_ending_if_due();
        if self.guard.writer.room.topup().take() {
            self.guard.top_up_taken();
        }
        // A hold that took the domain mutably may have changed what the launch view reads. Whether
        // it did is decided here, under the lock, and the notice is owed from this point: the guard's
        // fields send it once the lock is let go. Nothing is told while the thread unwinds.
        if self.mutated && !std::thread::panicking() {
            let key = (
                self.guard.state(),
                self.guard.launch_standing(),
                self.guard.holder(),
            );
            if self.guard.last_view.as_ref() != Some(&key) {
                self.guard.last_view = Some(key);
                self.guard.view_epoch += 1;
                self.notice.owed = true;
            }
        }
        #[cfg(debug_assertions)]
        HELD.with(|held| held.set(held.get() - 1));
    }
}

impl std::ops::Deref for InputGuard<'_> {
    type Target = InputDomain;

    fn deref(&self) -> &InputDomain {
        &self.guard
    }
}

impl std::ops::DerefMut for InputGuard<'_> {
    fn deref_mut(&mut self) -> &mut InputDomain {
        self.mutated = true;
        &mut self.guard
    }
}

/// The root editor's driver to look at, with the input domain held for as long as it is looked at.
///
/// Only a session held mutably steps the machine, through [`FenceGuard`].
#[derive(Debug)]
pub struct FenceView<'a> {
    guard: InputGuard<'a>,
}

impl<'a> FenceView<'a> {
    /// Looks at the driver of a managed session; `None` for one that has none.
    pub(crate) fn of(guard: InputGuard<'a>) -> Option<Self> {
        guard.fence.is_some().then_some(Self { guard })
    }
}

impl std::ops::Deref for FenceView<'_> {
    type Target = FenceDriver;

    fn deref(&self) -> &FenceDriver {
        self.guard
            .fence
            .as_ref()
            .expect("a view is made only for a session that has a driver")
    }
}

/// The root editor's driver to step, with the input domain held for as long as it is.
#[derive(Debug)]
pub struct FenceGuard<'a> {
    guard: InputGuard<'a>,
}

impl<'a> FenceGuard<'a> {
    /// Looks at the driver of a managed session; `None` for one that has none.
    pub(crate) fn of(guard: InputGuard<'a>) -> Option<Self> {
        guard.fence.is_some().then_some(Self { guard })
    }
}

impl std::ops::Deref for FenceGuard<'_> {
    type Target = FenceDriver;

    fn deref(&self) -> &FenceDriver {
        self.guard
            .fence
            .as_ref()
            .expect("a guard is made only for a session that has a driver")
    }
}

impl std::ops::DerefMut for FenceGuard<'_> {
    fn deref_mut(&mut self) -> &mut FenceDriver {
        self.guard
            .fence
            .as_mut()
            .expect("a guard is made only for a session that has a driver")
    }
}

/// What one stimulus to the root editor's machine left for the session.
#[derive(Debug, Default)]
pub struct Applied {
    /// What the stimulus says about itself.
    pub outcome: FenceOutcome,
    /// The steps that need the session, in the machine's order.
    pub owed: Vec<Step>,
}

/// What accepting a batch of a client's input produced.
#[derive(Debug)]
pub struct Accepted {
    /// What the caller is told.
    pub accepted: InputAccepted,
    /// The steps that need the session.
    pub owed: Vec<Step>,
    /// Whether this input opened the gate the response lane was waiting on.
    pub opened_the_gate: bool,
}

/// The handles the terminal's writer shares with the domain.
///
/// The writer thread holds clones of them. They are the one place a thread other than a holder of
/// the domain reads or writes its state, and each is an atomic or the writer's own gate.
#[derive(Debug)]
pub(crate) struct WriterHandles {
    /// The boundary the writer and a lease change share.
    pub(crate) gate: Arc<Mutex<()>>,
    /// Set by the writer on its way out, when the terminal will take nothing more.
    pub(crate) terminal_gone: Arc<AtomicBool>,
    /// What is queued for the pseudo-terminal, across every producer, in entries and bytes: charged
    /// as a batch is queued, and given back by the writer.
    pub(crate) room: Arc<InputRoom>,
    /// The part of that which belongs to the current lease.
    pub(crate) queued_lease_bytes: Arc<crate::runtime::LeaseBytes>,
    /// How many answers did not reach the application after they left the lane: past their lane
    /// deadline before the writer wrote any of them, or left unwritten by a writer that ended.
    pub(crate) dropped_replies: Arc<AtomicU64>,
    /// How many bytes of the host's own answers are queued and neither written nor dropped.
    pub(crate) unwritten_replies: Arc<AtomicUsize>,
    /// Whether the application is inside a bracketed paste, as the writer has delivered it.
    pub(crate) delivered_paste_open: Arc<AtomicU64>,
    /// The lease whose open paste the writer ended when it dropped a batch of that lease, as one
    /// more than its epoch; zero before any. The writer clears the latch above when it ends the
    /// paste, so this is what tells the end of that lease that a paste was closed.
    pub(crate) paste_ended_at_a_drop: Arc<AtomicU64>,
    /// The lease epoch the writer compares every queued batch against.
    pub(crate) input_fence: Arc<AtomicU64>,
    /// Set while a lease change is queued for the writer and not yet taken.
    pub(crate) lease_change_queued: Arc<AtomicBool>,
    /// What the writer wrote to the pseudo-terminal, for this host's own tests.
    #[cfg(feature = "testing")]
    pub(crate) terminal_writes: Arc<crate::testing::TerminalWrites>,
    /// The stop the writer stands in when it has taken a batch, for this host's own tests.
    #[cfg(feature = "testing")]
    pub(crate) writer_hold: Arc<crate::testing::Stall>,
    /// The stop the pump stands in when it has read the room for the answers in the lane, for this
    /// host's own tests.
    #[cfg(feature = "testing")]
    pub(crate) pump_hold: Arc<crate::testing::Stall>,
    /// The stop the writer stands in when it has dropped a batch and told the session, before it
    /// ends the application's open paste, for this host's own tests.
    #[cfg(feature = "testing")]
    pub(crate) drop_hold: Arc<crate::testing::Stall>,
}

impl WriterHandles {
    fn new() -> Self {
        Self {
            gate: Arc::new(Mutex::new(())),
            terminal_gone: Arc::new(AtomicBool::new(false)),
            room: Arc::default(),
            queued_lease_bytes: Arc::new(crate::runtime::LeaseBytes::new()),
            dropped_replies: Arc::new(AtomicU64::new(0)),
            unwritten_replies: Arc::new(AtomicUsize::new(0)),
            delivered_paste_open: Arc::new(AtomicU64::new(0)),
            paste_ended_at_a_drop: Arc::new(AtomicU64::new(0)),
            input_fence: Arc::new(AtomicU64::new(0)),
            lease_change_queued: Arc::new(AtomicBool::new(false)),
            #[cfg(feature = "testing")]
            terminal_writes: Arc::default(),
            #[cfg(feature = "testing")]
            writer_hold: Arc::default(),
            #[cfg(feature = "testing")]
            pump_hold: Arc::default(),
            #[cfg(feature = "testing")]
            drop_hold: Arc::default(),
        }
    }
}

/// What spelling the console's key records take for this session's terminal.
///
/// The session publishes it after each batch of the application's output, in the place it tells the
/// recogniser about bracketed paste, because the canonical parser is the only thing that knows what
/// the application and the backend asked for. A write is spelled under the lock that accepts it, so
/// the choice and the write are one step: a write that follows output a person has seen is spelled
/// under the state that output set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ConsoleInput {
    /// Whether the owned backend asked for key records, or never did.
    pub fidelity: Fidelity,
    /// What the legacy spelling has to honour: DEC mode 1, and the keyboard protocol negotiated.
    pub keyboard: Keyboard,
}

impl ConsoleInput {
    /// What a session that has not heard from its application is in: legacy input, in the ordinary
    /// encoding.
    pub(crate) const INITIAL: Self = Self {
        fidelity: Fidelity::LegacyVt,
        keyboard: Keyboard {
            application_cursor_keys: false,
            negotiated: kr_term::modes::KeyboardEncoding::Legacy,
        },
    };
}

/// What one write carries, before it is bytes.
pub(crate) enum Entering<'a> {
    /// Bytes a client spelled, which are forwarded unchanged.
    Bytes(&'a [u8]),
    /// Key records, which the domain spells for the terminal under the lock that accepts the write.
    Keys(&'a [KeyRecord]),
}

/// The position in the caller's ordered input stream that a write carries, and what the write does
/// with it.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Sequence {
    /// The write is one of the stream's frames: the position must be the next one, and the write
    /// takes it.
    Take(u64),
    /// The position must be the next one, and the write takes none: the stream's next frame
    /// carries the same number. Only a write that the host makes on the caller's behalf, and that
    /// the caller's own frames are ordered around, is entered so.
    CheckOnly(u64),
}

impl Sequence {
    const fn write_position(self) -> u64 {
        match self {
            Self::Take(position) | Self::CheckOnly(position) => position,
        }
    }
}

/// What a write that was entered as a paste of a path came to.
#[derive(Debug)]
pub struct PasteAccepted {
    /// What accepting the batch produced, which the caller handles as it handles any write.
    pub accepted: Accepted,
    /// Where the terminal's writer says what became of the batch.
    pub settled: tokio::sync::oneshot::Receiver<Delivered>,
}

/// Everything a keystroke and the recogniser's timer touch.
#[derive(Debug)]
pub struct InputDomain {
    /// The session's lifecycle state. Whether input is accepted is a question about it, so it lives
    /// here: the admission of a close and the refusal of the next keystroke are one step.
    state: SessionState,
    /// What the session's application is doing. It lives here, beside the lifecycle state, because
    /// a read of a session that something holds finds it here: the application's producer writes
    /// it as each fact joins, and nothing that writes it waits for the session, so a turn that
    /// begins during a hold is in the answer from the evidence loop's next read of the broker. A
    /// question cannot begin during a hold: its creation runs with the session taken.
    application_state: Option<ApplicationState>,
    /// The session this domain belongs to, which a keystroke's request names.
    session_id: SessionId,
    lease: InputLease,
    framer: PasteFramer,
    /// What the console's key records are spelled as, published by the session.
    console: ConsoleInput,
    /// What a lease that ended without anybody asking left behind, waiting to be reported.
    ///
    /// A takeover reports what the lease it displaced lost, in its own answer. A lease the host
    /// ends by itself - because the application changed the keyboard negotiation to one that holder
    /// cannot produce - has no such answer to be reported in, and dropping the count would make the
    /// interruption unreportable. It is carried here until the next acquire, which reports it with
    /// its own.
    interrupted: Interrupted,
    /// When the authority behind the bytes the recogniser is still holding runs out.
    ///
    /// A held delimiter prefix is queued later than the write that produced it: by its own
    /// deadline, by the paste mode being turned off, or by the next write completing it. It is
    /// still that write's authority that admitted it. The tightest deadline of the writes whose
    /// bytes are in the prefix is what it carries, so a prefix that outlived the grant behind it
    /// is fenced with everything else that grant sent.
    held_input_deadline: Option<u64>,
    /// The same, in UTC milliseconds: the end of the membership lease a local owner's bytes were
    /// accepted under, which a wall clock set forward passes while the continuous clock does not.
    held_input_utc_deadline: Option<u64>,
    /// What each attachment was granted. Written by the attach and the detach, which take the
    /// session and then this, and read by a keystroke, which takes only this.
    capabilities: BTreeMap<AttachmentId, CanonicalSet<AttachmentCapability>>,
    /// The attachments made under a grant: by every caller but the local owner, whichever socket
    /// it came in on.
    ///
    /// An authority revision fences what those attachments were admitted to do, and an attachment
    /// identifier is the only thing the input lease records about who holds it. The local owner's
    /// attachments are not in here, because its authority is the operating-system identity the
    /// socket authenticated and no revision replaces that.
    ///
    /// Each is kept with the grant and the device its caller carried, which is what a revision's
    /// reach is read against.
    granted_attachments: BTreeMap<AttachmentId, GrantedBy>,
    /// What is queued for the pseudo-terminal and not yet handed to its writer, in order.
    ///
    /// Only [`InputDomain::take_pending`] takes from it, and it stops at a published fence the
    /// bridge's writer has not written yet.
    pending: VecDeque<Queued>,
    /// Accepted bytes the root editor's machine is holding for a reader transition.
    held_input_bytes: usize,
    /// The guard of the write that left the recogniser's held prefix: the prefix's later entry is
    /// paid for by its claim. It moves into the batch the prefix becomes, and is dropped with the
    /// prefix when nothing holds it any more.
    held_guard: Option<Arc<ClaimGuard>>,
    /// The input lanes bound to this session, by identity.
    lanes: BTreeMap<LaneId, Lane>,
    /// A mark for each parent connection whose withdrawal has begun and not ended, so a lane that
    /// binds in the middle of it starts refused.
    parents_closed: BTreeSet<ConnectionId>,
    /// The next lane identity.
    next_lane: u64,
    /// The room kept for the lane of the view that holds the keys, when it has a lane.
    window: Option<Window>,
    /// The epoch whose window ended in the hold that is under way, until the hold says what its
    /// end discarded.
    ending: Option<Ending>,
    writer: WriterHandles,
    /// The root editor's fence and detach machine, for a managed session.
    ///
    /// `None` is a session that claims none of that contract: a `native_compat` shell, where input
    /// forwards like any application's, Ctrl-D is the shell's own and nothing is ever installed in
    /// an editor.
    fence: Option<FenceDriver>,
    /// The authority revision this worker last installed and acknowledged.
    ///
    /// It is here, with the lease and the input fence, because installing a revision and fencing
    /// the input granted under what it removed are one step: a keystroke that was validated under
    /// an earlier revision is refused from the moment this moves, and the lease of a caller the
    /// revision reaches is gone in the same hold.
    revision: Option<AuthorityRevision>,
    /// Steps of the root editor's machine that need the session, left here by a keystroke or the
    /// timer, which cannot take it: events, nothing else. The next stimulus the session applies
    /// hands them back in front of its own steps, or the pump carries them out.
    owed: Vec<Step>,
    /// The last takeover receipt the machine completed.
    takeover_receipt: Option<TakeoverReceipt>,
    /// The callers waiting for a reader to say what it did with their launch.
    ///
    /// They live beside the machine, because every answer is produced by a step of the machine: an
    /// answer that arrives with a closure, a lost bridge or a reader's decision is delivered on
    /// the same step that produced it, and none can be dropped on the way out.
    launches: BTreeMap<
        LaunchTransactionId,
        tokio::sync::oneshot::Sender<crate::fence::driver::LaunchAnswer>,
    >,
    /// Commands a reader installed after their transaction had been revoked.
    late_installations: Vec<kr_protocol::root::ShellLaunchResult>,
    /// What the launch view read at the end of the last hold that changed it.
    last_view: Option<ViewKey>,
    /// How many times a hold has changed what the launch view reads.
    view_epoch: u64,
}

/// What a launch surface read depends on in this domain: the lifecycle state, the launch standing
/// and the holder of the input lease.
type ViewKey = (SessionState, Option<LaunchStanding>, Option<AttachmentId>);

/// An epoch whose window ended in a hold that has not yet said how much the end discarded.
#[derive(Debug)]
struct Ending {
    /// The lane that spent the window and the epoch it belonged to, when the window had a lane.
    window: Option<(LaneId, u64)>,
    /// What the end has discarded so far.
    fenced: u64,
    /// Kept open past the end of the hold that began it, for a count the next hold completes.
    deferred: bool,
}

/// Returns whichever of two authority deadlines ends first.
///
/// A null deadline is authority that does not expire, so it never shortens the other one and never
/// replaces one that does expire.
const fn tightest(left: Option<u64>, right: Option<u64>) -> Option<u64> {
    match (left, right) {
        (Some(left), Some(right)) => Some(if left < right { left } else { right }),
        (Some(only), None) | (None, Some(only)) => Some(only),
        (None, None) => None,
    }
}

/// The refusal an unauthenticated managed session owes a client's bytes.
fn unauthenticated() -> WorkerError {
    WorkerError::PreconditionFailed {
        detail: "this session's root integration has not been authenticated, so it accepts no \
                 external input yet"
            .to_owned(),
    }
}

/// The refusal a lease gives a write, as the worker reports it.
fn lease_refusal(checked: std::result::Result<(), LeaseRefusal>) -> Result<()> {
    match checked {
        Ok(()) => Ok(()),
        Err(LeaseRefusal::LeaseLost) => Err(WorkerError::LeaseLost),
        Err(LeaseRefusal::OutOfOrder { expected, received }) => Err(WorkerError::InvalidArgument(
            format!("input sequence {received} does not follow {expected}"),
        )),
    }
}

impl InputDomain {
    /// Creates the domain of a session that has not started its shell.
    pub(crate) fn new(session_id: SessionId) -> Self {
        Self {
            state: SessionState::Creating,
            application_state: None,
            session_id,
            lease: InputLease::new(),
            framer: PasteFramer::new(),
            console: ConsoleInput::INITIAL,
            interrupted: Interrupted::default(),
            held_input_deadline: None,
            held_input_utc_deadline: None,
            capabilities: BTreeMap::new(),
            granted_attachments: BTreeMap::new(),
            pending: VecDeque::new(),
            held_input_bytes: 0,
            held_guard: None,
            lanes: BTreeMap::new(),
            parents_closed: BTreeSet::new(),
            next_lane: 0,
            window: None,
            ending: None,
            writer: WriterHandles::new(),
            fence: None,
            revision: None,
            owed: Vec::new(),
            takeover_receipt: None,
            launches: BTreeMap::new(),
            late_installations: Vec::new(),
            last_view: None,
            view_epoch: 0,
        }
    }

    /// Returns how many times a hold has changed what the launch view reads.
    #[must_use]
    pub const fn view_epoch(&self) -> u64 {
        self.view_epoch
    }

    // -----------------------------------------------------------------------------------------
    // The lifecycle.
    // -----------------------------------------------------------------------------------------

    /// Returns the lifecycle state.
    #[must_use]
    pub const fn state(&self) -> SessionState {
        self.state
    }

    /// Moves the lifecycle.
    pub(crate) const fn set_state(&mut self, state: SessionState) {
        self.state = state;
    }

    /// Returns what the session's application is doing.
    #[must_use]
    pub const fn application_state(&self) -> Option<ApplicationState> {
        self.application_state
    }

    /// Sets what the session's application is doing, and returns whether that changed anything.
    ///
    /// A session that no longer accepts input has no application to describe: closing leaves the
    /// state as it was, and nothing sets it again afterwards.
    pub(crate) fn set_application_state(&mut self, state: Option<ApplicationState>) -> bool {
        if !self.state.accepts_input() || self.application_state == state {
            return false;
        }
        self.application_state = state;
        true
    }

    /// Puts the state the session itself gives its application: the shell at its prompt when the
    /// shell has launched, and none once the session has closed.
    pub(crate) const fn put_application_state(&mut self, state: Option<ApplicationState>) {
        self.application_state = state;
    }

    /// Returns the session this domain belongs to.
    #[must_use]
    pub const fn session_id(&self) -> SessionId {
        self.session_id
    }

    // -----------------------------------------------------------------------------------------
    // What the terminal's writer shares.
    // -----------------------------------------------------------------------------------------

    /// Returns the handles the terminal's writer is started with.
    pub(crate) const fn writer(&self) -> &WriterHandles {
        &self.writer
    }

    /// Returns the boundary the writer and a lease change share.
    ///
    /// Inside it are the fence, one write that refuses to wait, and the accounting for what that
    /// write sent; outside it is the waiting for a terminal with no room. A lease change takes the
    /// same boundary, which is what makes "this lease's bytes are no longer wanted" and "these bytes
    /// have just been written" one order rather than two races.
    #[must_use]
    pub fn input_gate(&self) -> Arc<Mutex<()>> {
        Arc::clone(&self.writer.gate)
    }

    /// Returns the latch the writer sets when the terminal will take nothing more.
    ///
    /// The writer holds it for the one moment it ends: a terminal that has gone. From then on this
    /// session refuses input rather than acknowledging bytes nothing will write.
    #[must_use]
    pub fn terminal_gone_latch(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.writer.terminal_gone)
    }

    /// Returns the room the writer gives back as the application takes its input.
    #[must_use]
    pub fn input_room(&self) -> Arc<InputRoom> {
        Arc::clone(&self.writer.room)
    }

    /// Returns what this worker holds for the terminal: what is queued for it, with the writer or
    /// being written, and what the root editor's machine is holding for a reader transition.
    ///
    /// What the machine holds has been accepted and not delivered, so it is against the same bound.
    /// Leaving it out would let a client that keeps typing through a hold exceed the bound without
    /// limit.
    #[must_use]
    fn held_for_the_terminal(&self) -> Cost {
        self.writer.room.held().plus(Cost {
            frames: self.fence.as_ref().map_or(0, FenceDriver::held_frames),
            bytes: self.held_input_bytes,
        })
    }

    /// Returns what admission reads: what is held, what the window keeps back for its lane, and
    /// what accepted writes may still add.
    #[must_use]
    fn committed(&self) -> Cost {
        self.held_for_the_terminal()
            .plus(self.reserved())
            .plus(self.writer.room.promised())
    }

    /// Returns the unused part of the window.
    fn reserved(&self) -> Cost {
        self.window
            .as_ref()
            .map_or_else(Cost::default, |window| window.reserved)
    }

    /// Returns the room's terms: `held + reserved + promised + free` is the room, and `free` is
    /// what is left of it, never below nothing. A write whose key the machine holds back promises
    /// its whole claim, and when the timer releases the key, the entry it becomes is counted in
    /// `held` beside that promise until the batch is done: one entry too many for each such write.
    /// A local write is admitted against the sum, so only the last of them can leave the sum above
    /// the room, by one entry; a lane's frames are admitted against the window alone, so each
    /// frame the window holds can add one. The queue itself, and so the worker's own storage,
    /// never passes the room.
    #[must_use]
    pub fn ledger(&self) -> Ledger {
        let held = self.held_for_the_terminal();
        let reserved = self.reserved();
        let promised = self.writer.room.promised();
        Ledger {
            held,
            reserved,
            promised,
            free: ROOM.minus(held.plus(reserved).plus(promised)),
            outstanding: self
                .window
                .as_ref()
                .map_or_else(Cost::default, |window| window.outstanding.get()),
        }
    }

    /// Returns the counter holding the current lease's share of the queue.
    #[must_use]
    pub fn queued_lease_bytes(&self) -> Arc<crate::runtime::LeaseBytes> {
        Arc::clone(&self.writer.queued_lease_bytes)
    }

    /// Returns the counter the writer takes each answer's bytes off as they reach the terminal or
    /// are dropped.
    #[must_use]
    pub fn unwritten_replies(&self) -> Arc<AtomicUsize> {
        Arc::clone(&self.writer.unwritten_replies)
    }

    /// Returns the flag the writer clears when it has answered a lease change.
    #[must_use]
    pub fn lease_change_queued(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.writer.lease_change_queued)
    }

    /// Returns the writer's record of whether the application is inside a bracketed paste.
    #[must_use]
    pub fn delivered_paste_open(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.writer.delivered_paste_open)
    }

    /// Returns the epoch a batch must carry to still be written.
    ///
    /// Everything queued under an earlier epoch is stale. A takeover, a release, a detach or a
    /// close moves this, and the writer drops whatever it is still holding from before.
    #[must_use]
    pub const fn input_fence(&self) -> u64 {
        self.lease.epoch()
    }

    /// Returns how many answers did not reach the application after they left the response lane,
    /// as [`crate::session::Session::replies_dropped`] says.
    #[must_use]
    pub fn replies_dropped(&self) -> u64 {
        self.writer.dropped_replies.load(Ordering::Acquire)
    }

    // -----------------------------------------------------------------------------------------
    // The lease.
    // -----------------------------------------------------------------------------------------

    /// Returns the input lease.
    #[must_use]
    pub fn lease(&self) -> InputLeaseState {
        self.lease.to_wire()
    }

    /// Returns the attachment holding the input lease.
    #[must_use]
    pub const fn holder(&self) -> Option<AttachmentId> {
        self.lease.holder()
    }

    /// Returns the lease's epoch.
    #[must_use]
    pub const fn epoch(&self) -> u64 {
        self.lease.epoch()
    }

    /// Returns the lease as the root-editor machine reads it.
    fn lease_view(&self) -> LeaseView {
        LeaseView {
            epoch: InputLeaseEpoch::new(self.lease.epoch()),
            holder: self.lease.holder(),
        }
    }

    /// Takes the lease for an attachment, and returns what the ending lease had queued.
    ///
    /// The caller holds the session's guard, as for every change of the lease.
    pub(crate) fn acquire(
        &mut self,
        attachment_id: AttachmentId,
        connection_id: ConnectionId,
    ) -> u64 {
        self.lease.acquire(attachment_id, connection_id)
    }

    /// Releases the lease held by an attachment at an epoch, and returns what it had queued, or
    /// nothing when the caller does not hold it.
    ///
    /// The caller holds the session's guard, as for every change of the lease.
    pub(crate) fn release(&mut self, attachment_id: AttachmentId, epoch: u64) -> Option<u64> {
        self.lease.release(attachment_id, epoch)
    }

    /// Releases the lease when the attachment holds it, and returns what it had queued.
    ///
    /// The caller holds the session's guard, as for every change of the lease.
    pub(crate) fn release_attachment(&mut self, attachment_id: AttachmentId) -> u64 {
        self.lease.release_attachment(attachment_id)
    }

    /// Closes the framing a takeover leaves, and the deadlines of the prefix it discards.
    ///
    /// The held delimiter prefix goes with it, so the deadline that prefix was carrying goes too.
    /// Leaving it would put an ended actor's authority on the next actor's first keystrokes: the
    /// bytes it belonged to have been discarded, and the deadline is a fact about those bytes.
    pub(crate) fn close_framing_for_takeover(&mut self) -> TakeoverFraming {
        self.forget_the_held_prefix_authority();
        self.framer.close_for_takeover()
    }

    /// Takes the delimiter prefix the recogniser holds for the lease's holder, with its deadlines,
    /// and returns how many bytes it was. An open paste is left for the end of the lease to close.
    fn take_held_prefix(&mut self) -> u64 {
        self.forget_the_held_prefix_authority();
        self.framer.discard_held_prefix() as u64
    }

    /// Forgets the authority and the claim of the prefix that is being discarded.
    fn forget_the_held_prefix_authority(&mut self) {
        self.held_input_deadline = None;
        self.held_input_utc_deadline = None;
        // The prefix goes, so the claim that paid for its later entry has nothing left to pay for.
        // Dropping the guard takes no lock; the end of this hold carries out the top-up it asks for.
        self.held_guard = None;
    }

    /// Ends the lease that was in force and returns what it left the writer holding.
    ///
    /// The fence and the count are one step, taken on the boundary the writer also takes: after
    /// this returns, no write of that lease's bytes can begin, and none was part way through while
    /// the count was taken. That is what makes the number a receipt can quote exact rather than an
    /// estimate of what a writer might still be doing.
    ///
    /// `base` is what the lease's end discards beyond what the writer still held: the queue the
    /// release took and the delimiter prefix the framer dropped. The window ends here and its
    /// lane is told at [`Self::settle_ending`], which adds what the root editor's machine held,
    /// so the notice carries the whole count.
    ///
    /// The caller holds the session's guard, as for every change of the lease.
    pub(crate) fn end_lease(&mut self, base: u64) -> LeaseEnded {
        // An ending an earlier hold kept open is told as it stands: its count cannot grow now.
        if let Some(stale) = self.ending.take() {
            self.announce_end(&stale);
        }
        let gate = Arc::clone(&self.writer.gate);
        let boundary = gate.lock().expect("the input boundary is not poisoned");
        // Read before the fence goes out. The writer clears this latch when it sees the fence
        // change, so a read afterwards can find the zero the writer wrote for this very change and
        // report that no paste was interrupted when one was. Before the fence, no writer can have
        // seen it, and a latch an *earlier* change left set was reported by that change.
        let paste_open_for = self.writer.delivered_paste_open.load(Ordering::Acquire);
        // Read after the latch: the writer marks the paste it ends at a drop before it clears the
        // latch, so a latch found clear for that reason comes with the mark.
        let paste_ended_for = self.writer.paste_ended_at_a_drop.load(Ordering::Acquire);
        self.publish_lease();
        let left = self.writer.queued_lease_bytes.take(self.lease.epoch()) as u64;
        drop(boundary);
        // The window ends with the lease, in this hold. Its lane is told, and the new holder's
        // lane gets the next window, when the hold says what the end discarded.
        self.ending = Some(Ending {
            window: self.window.take().map(|window| (window.lane, window.epoch)),
            fenced: base.saturating_add(left),
            deferred: false,
        });
        LeaseEnded {
            left,
            paste_open_for,
            paste_ended_for,
        }
    }

    /// Publishes the lease as it now stands to the writer.
    ///
    /// The fence goes out here, with the change itself. Everything that reads what the lease that
    /// just ended left behind reads it afterwards, so the writer can no longer be adding to that
    /// count or writing from it while it is being counted.
    pub(crate) fn publish_lease(&mut self) {
        self.writer
            .input_fence
            .store(self.lease.epoch(), Ordering::Release);
        // The writer is told the lease moved, so a paste the old lease left open at the
        // application is closed even when nothing follows it. One outstanding notice answers every
        // change that happens before the writer takes it, because what the writer then reads is
        // the fence as it stands rather than the change that queued the notice.
        if !self.writer.lease_change_queued.swap(true, Ordering::AcqRel) {
            self.pending
                .push_back(Queued::Batch(Carried::plain(InputBatch::LeaseChanged)));
        }
    }

    /// Records what a lease the host ended by itself left behind, to be reported by the next
    /// acquire.
    pub(crate) fn carry_interrupted(
        &mut self,
        discarded_queue: u64,
        ended: &LeaseEnded,
        framing: &TakeoverFraming,
        paste_was_ours: bool,
    ) {
        self.interrupted.bytes = self
            .interrupted
            .bytes
            .saturating_add(discarded_queue)
            .saturating_add(ended.left)
            .saturating_add(framing.discarded_prefix.len() as u64);
        self.interrupted.closed_open_paste |= framing.terminator.is_some() || paste_was_ours;
    }

    /// Adds bytes to what a lease the host ended by itself left behind.
    pub(crate) fn carry_bytes(&mut self, bytes: u64) {
        self.interrupted.bytes = self.interrupted.bytes.saturating_add(bytes);
    }

    /// Takes what a lease the host ended by itself left behind.
    pub(crate) fn take_interrupted(&mut self) -> Interrupted {
        std::mem::take(&mut self.interrupted)
    }

    /// Returns what a lease the host ended by itself left behind and nobody has been told about.
    #[must_use]
    pub const fn interrupted_input(&self) -> Interrupted {
        self.interrupted
    }

    // -----------------------------------------------------------------------------------------
    // The authority revision.
    // -----------------------------------------------------------------------------------------

    /// Returns the authority revision this worker last installed and acknowledged.
    #[must_use]
    pub const fn revision(&self) -> Option<AuthorityRevision> {
        self.revision
    }

    /// Installs the revision the controller now holds.
    pub(crate) const fn install_revision(&mut self, revision: AuthorityRevision) {
        self.revision = Some(revision);
    }

    /// Refuses an action validated under a revision this worker has installed past.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::PermissionDenied`] when a later revision is installed.
    pub fn check_validated_revision(&self, validated: Option<AuthorityRevision>) -> Result<()> {
        let Some(validated) = validated else {
            return Ok(());
        };
        if self
            .revision
            .is_some_and(|held| held.get() > validated.get())
        {
            return Err(WorkerError::PermissionDenied {
                detail: format!(
                    "this action was admitted under authority revision {validated}, and this \
                     worker holds a later one"
                ),
            });
        }
        Ok(())
    }

    /// Leaves steps for the session to carry out: the pump, or the next stimulus it applies.
    ///
    /// A keystroke and the timer leave only `editor_busy` events: the stimuli they make cannot
    /// order the removal of an attachment, an interrupt or the answer to a command hook, which are
    /// the steps whose order against bytes matters.
    pub(crate) fn owe(&mut self, steps: Vec<Step>) {
        debug_assert!(
            steps.iter().all(|step| matches!(step, Step::EditorBusy(_))),
            "a keystroke or the timer left a step for the session that is not an event: {steps:?}"
        );
        self.owed.extend(steps);
    }

    /// Takes the steps left for the pump.
    pub(crate) fn take_owed(&mut self) -> Vec<Step> {
        std::mem::take(&mut self.owed)
    }

    /// Returns whether steps are left for the pump.
    #[must_use]
    pub fn is_owed(&self) -> bool {
        !self.owed.is_empty()
    }

    /// Records whether the response lane still holds replies after a drain.
    ///
    /// A keystroke that sees this asks the pump to look again, because the lane is the session's
    /// and a keystroke does not take the session. So does the writer, when room comes back.
    pub(crate) fn set_replies_waiting(&self, waiting: bool) {
        self.writer.room.set_replies_waiting(waiting);
    }

    /// Records when the first answer that waits in the lane lapses, so that the pump looks again
    /// then, and returns whether that is a change.
    pub(crate) fn set_reply_expiry(&self, at_ms: Option<u64>) -> bool {
        self.writer.room.set_reply_expiry(at_ms)
    }

    /// Says that answers wait in the lane, before the room is read for them, so that room the
    /// writer gives back during the pass wakes the pump.
    pub(crate) fn publish_waiting_replies(&self) {
        self.writer.room.publish_waiting_replies();
    }

    /// Returns whether the response lane held replies the gate allows out when it was last
    /// drained, which the next keystroke asks the pump to take.
    #[must_use]
    pub fn replies_waiting(&self) -> bool {
        self.writer.room.replies_waiting()
    }

    // -----------------------------------------------------------------------------------------
    // What each attachment was granted.
    // -----------------------------------------------------------------------------------------

    /// Records what an attachment was granted.
    pub(crate) fn grant(
        &mut self,
        attachment_id: AttachmentId,
        capabilities: CanonicalSet<AttachmentCapability>,
    ) {
        self.capabilities.insert(attachment_id, capabilities);
    }

    /// Returns the capabilities one attachment was granted.
    #[must_use]
    pub fn capabilities(
        &self,
        attachment_id: AttachmentId,
    ) -> Option<&CanonicalSet<AttachmentCapability>> {
        self.capabilities.get(&attachment_id)
    }

    /// Records that an attachment was admitted under a grant.
    pub(crate) fn note_granted_attachment(&mut self, attachment_id: AttachmentId, by: GrantedBy) {
        self.granted_attachments.insert(attachment_id, by);
    }

    /// Returns whether the attachment was admitted under a grant.
    #[must_use]
    pub fn holds_granted_attachment(&self, attachment_id: AttachmentId) -> bool {
        self.granted_attachments.contains_key(&attachment_id)
    }

    /// Returns whether an attachment made under a grant is within the reach of a revision.
    #[must_use]
    pub fn granted_attachment_within(
        &self,
        attachment_id: AttachmentId,
        reach: &kr_protocol::worker::RevisionReach,
    ) -> bool {
        self.granted_attachments
            .get(&attachment_id)
            .is_some_and(|by| reach.names(by.grant_id, by.device_id))
    }

    /// Forgets an attachment: what it was granted, and that it was made under a grant.
    pub(crate) fn forget_attachment(&mut self, attachment_id: AttachmentId) {
        self.capabilities.remove(&attachment_id);
        self.granted_attachments.remove(&attachment_id);
    }

    // -----------------------------------------------------------------------------------------
    // The queue for the terminal.
    // -----------------------------------------------------------------------------------------

    /// Queues one batch for the pseudo-terminal, counted against the session's input budget.
    ///
    /// Every producer goes through here, because the writer releases every piece it writes against
    /// the same counter: charging only some of them would make the count drift down until it
    /// stopped bounding anything.
    pub(crate) fn queue_input(&mut self, batch: InputBatch) {
        self.queue_carried_at(self.pending.len(), Carried::plain(batch));
    }

    /// Queues one batch at a place in the queue for the terminal, counted as [`Self::queue_input`]
    /// counts it. A batch that already owes the room, because the machine released it behind a
    /// step of the session's, is not charged a second time.
    fn queue_carried_at(&mut self, at: usize, mut carried: Carried) {
        self.start_debt(&mut carried);
        if let InputBatch::Lease { epoch, .. } = carried.batch {
            self.writer
                .queued_lease_bytes
                .add(epoch, carried.batch.len());
            #[cfg(feature = "testing")]
            self.writer.terminal_writes.queued_a_lease_batch();
        }
        self.pending.insert(at, Queued::Batch(carried));
    }

    /// Charges the room for a batch, once: from here on the batch owes it, wherever it waits.
    fn start_debt(&self, carried: &mut Carried) {
        if carried.debt.is_none() {
            carried.debt = Some(self.writer.room.charge(&carried.batch));
        }
    }

    /// Takes the batches that may be written to the pseudo-terminal now, in the order they were
    /// queued. Each carries what it owes the room and the guard of its write, which stay owed until
    /// the batch is dropped.
    ///
    /// It stops at a published fence the bridge's writer has not written yet, while the machine
    /// still holds that fence, and leaves it and everything behind it queued. A reader takes what is
    /// on its endpoint before it acts on a key, and only what is already there, so a key that
    /// reached the shell ahead of the fence it was released under would be accepted without it: the
    /// line it made would run without the capability the fence exists to mint. This is the only way
    /// out of the queue, and every batch for the terminal, the host's own replies included, goes
    /// through the queue, so no batch reaches the terminal around a fence. The one thing the
    /// terminal's writer writes of its own accord is the terminator that closes a paste a lease
    /// that has ended left open; it belongs to input queued before that lease ended, and it goes
    /// ahead of the batch whose taking showed the writer the change.
    ///
    /// When the writer reports the fence written, its connection ends and the loss has been
    /// recorded, or the machine drops the fence, the next flush takes what was waiting.
    pub(crate) fn take_pending(&mut self) -> Vec<Carried> {
        let mut taken = Vec::new();
        while let Some(queued) = self.pending.pop_front() {
            match queued {
                Queued::Batch(batch) => taken.push(batch),
                Queued::Fence(frame)
                    if self
                        .fence
                        .as_ref()
                        .is_some_and(|driver| driver.holds_back(frame)) =>
                {
                    self.pending.push_front(Queued::Fence(frame));
                    break;
                }
                // Written, gone with the connection it was handed to, or no longer the machine's.
                Queued::Fence(_) => {}
            }
        }
        taken
    }

    /// Gives back what the terminal's writer gives back for a batch it has written whole: the
    /// entry and its bytes in the room, the answer's place among the host's own answers, the
    /// bytes of an answer that were unwritten, and the bytes of a lease's batch that were queued.
    ///
    /// The writer settles each batch as it goes, so a host that takes batches out of the queue
    /// without a writer of its own, as a test that stands in for the terminal does, must settle
    /// them the same way, or the room stays charged for input that has long been written.
    pub(crate) fn settle_written(&self, batch: &InputBatch) {
        // Dropping what is owed gives back the entry and every byte that was not written.
        drop(self.writer.room.owed_for(batch));
        if matches!(batch, InputBatch::Reply { .. }) {
            crate::runtime::release(&self.writer.unwritten_replies, batch.len());
        }
        if let InputBatch::Lease { epoch, .. } = batch {
            self.writer.queued_lease_bytes.release(*epoch, batch.len());
        }
    }

    /// Returns how many batches wait in the queue for the terminal behind a published fence that
    /// still holds them back, for this host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn waiting_for_fence(&self) -> usize {
        self.pending
            .iter()
            .skip_while(|queued| match queued {
                Queued::Batch(_) => true,
                Queued::Fence(frame) => !self
                    .fence
                    .as_ref()
                    .is_some_and(|driver| driver.holds_back(*frame)),
            })
            .filter(|queued| matches!(queued, Queued::Batch(_)))
            .count()
    }

    /// Returns what the response lane may give up now: how many answers and how many bytes of them
    /// the queue for the terminal can take.
    ///
    /// Two bounds hold an answer, and both are this one's: its own share, so an application that
    /// asks questions without reading the answers cannot fill the terminal by itself, and the whole
    /// room, in entries and in bytes, so its share cannot be spent on top of a full queue. What the
    /// root editor's machine is holding counts towards the second, because it is accepted input on
    /// its way to the same terminal, as do the room the window keeps back for its lane and what
    /// accepted writes may still add. The whole room also leaves what the recogniser can still
    /// release: one more place and the longest delimiter, as a person's keys do.
    ///
    /// The lane keeps every answer past the allowance, under its own deadline, and the pump gives it
    /// up when room has come back: the writer gave a debt back, a guard returned its promise, or
    /// the window of a lane ended.
    pub(crate) fn reply_allowance(&self) -> DrainBudget {
        let held = self.committed();
        let kept = Cost::claimed_by(0);
        // The share's own count of bytes is what the answers hold, queued and neither written nor
        // dropped. The queue holds more than that: the keystrokes a takeover made stale stay in it
        // until the writer reaches them, and the count of the lease they were accepted under went
        // with the takeover, so taking the lease's share off the queue would charge them to the
        // answers.
        let unwritten = self.writer.unwritten_replies.load(Ordering::Acquire);
        DrainBudget {
            bytes: MAX_PENDING_REPLY_BYTES.saturating_sub(unwritten).min(
                MAX_QUEUED_INPUT_BYTES
                    .saturating_sub(held.bytes)
                    .saturating_sub(kept.bytes),
            ),
            replies: MAX_PENDING_REPLY_FRAMES
                .saturating_sub(self.writer.room.held_replies())
                .min(
                    MAX_QUEUED_INPUT_FRAMES
                        .saturating_sub(held.frames)
                        .saturating_sub(kept.frames - 1),
                ),
        }
    }

    /// Queues the host's own answers for the application.
    ///
    /// The caller drained the lane within [`Self::reply_allowance`], so every answer given here
    /// has its place. The lane bounds what it holds and this bounds what has left the lane and is
    /// waiting for an application that has stopped reading its input: one that asks questions and
    /// never reads the answers is answered no further than its share, and what it asked for past
    /// that waits in the lane for room or for its deadline, rather than growing this queue
    /// without limit or being lost.
    ///
    /// The root editor's machine hears of them once, after the whole batch is queued, in the order
    /// the terminal will get them: what the machine publishes because of them goes behind the bytes
    /// they are. Every byte the host puts into the terminal is accounted, not only a person's. What
    /// the machine said is returned when it was told; applying its answer drains the lane again,
    /// which must find this batch already in the queue rather than put the rest of the lane in
    /// front of it.
    pub(crate) fn queue_replies(
        &mut self,
        replies: Vec<crate::projection::LaneReply>,
    ) -> Option<Applied> {
        let mut queued_bytes = 0_u64;
        // Where the editor's cursor report goes: ahead of the run of replies that ends the queue
        // and still waits here for the writer (it waits only behind a fence the bridge's writer
        // has not written). The lane lets the report out first, and this keeps it first all the
        // way to the terminal. It stays behind a person's keys and a fence frame, and so behind
        // a reply queued before either: those keep their places.
        let mut ahead_of_replies = self
            .fence
            .as_ref()
            .is_some_and(FenceDriver::cursor_report_owed)
            .then(|| {
                let trailing = self
                    .pending
                    .iter()
                    .rev()
                    .take_while(|queued| {
                        matches!(
                            queued,
                            Queued::Batch(Carried {
                                batch: InputBatch::Reply { .. },
                                ..
                            })
                        )
                    })
                    .count();
                (trailing > 0).then(|| self.pending.len() - trailing)
            })
            .flatten();
        let mut cursor_reported = false;
        for reply in replies {
            // The lane gave up no more than `reply_allowance` allows, so each of these has the room
            // it needs. One that has not would be an answer taken from the lane and lost, and in a
            // build that checks that is a panic that names the mistake.
            debug_assert!(
                self.writer
                    .unwritten_replies
                    .load(Ordering::Acquire)
                    .saturating_add(reply.bytes.len())
                    <= MAX_PENDING_REPLY_BYTES
                    && self.writer.room.held_replies() < MAX_PENDING_REPLY_FRAMES
                    && admit(self.committed(), Cost::claimed_by(reply.bytes.len()),).is_ok(),
                "the response lane gave up an answer that has no room"
            );
            queued_bytes = queued_bytes.saturating_add(reply.bytes.len() as u64);
            self.writer
                .unwritten_replies
                .fetch_add(reply.bytes.len(), Ordering::AcqRel);
            let cursor_report = reply.cursor_report;
            // A reply adds no promise: nothing is accepted after it that it could pay for, it goes
            // through no recogniser, and it carries no guard. The room it needs is checked above.
            let batch = InputBatch::Reply {
                bytes: reply.bytes,
                expires_at_ms: reply.expires_at_ms,
            };
            match ahead_of_replies {
                Some(at) if cursor_report => {
                    self.queue_carried_at(at, Carried::plain(batch));
                    ahead_of_replies = Some(at + 1);
                }
                _ => self.queue_input(batch),
            }
            cursor_reported |= cursor_report;
        }
        if cursor_reported && let Some(driver) = self.fence.as_mut() {
            driver.cursor_report_queued();
        }
        if queued_bytes > 0
            && let Some(driver) = self.fence.as_mut()
        {
            let effects = driver.host_reply_queued(queued_bytes);
            return Some(self.apply_effects(effects));
        }
        None
    }

    // -----------------------------------------------------------------------------------------
    // The recogniser.
    // -----------------------------------------------------------------------------------------

    /// Returns what the response lane is allowed to write right now.
    ///
    /// A reply must not land in the middle of a bracketed paste or a recognised human input frame,
    /// because the application would read it as part of what the person was typing.
    ///
    /// While the root editor is owed the reply to its cursor question the gate also says so: the
    /// editor reads that reply from the same input as everything else the terminal sends, and
    /// bytes that come ahead of it are read as part of it, so the lane lets the cursor report out
    /// first and holds every other reply behind it.
    #[must_use]
    pub fn lane_gate(&self) -> kr_term::lane::LaneGate {
        kr_term::lane::LaneGate {
            paste_open: self.framer.paste_open(),
            // No backend this host drives is qualified to take a reply inside an open paste.
            backend_handles_paste_interleave: false,
            // A delimiter this framer is still holding is the first bytes of a frame the person is
            // part way through sending. A reply written in the middle of it would arrive inside
            // what the application reads as one key.
            human_frame_open: self.framer.held_len() > 0,
            cursor_report_first: self
                .fence
                .as_ref()
                .is_some_and(FenceDriver::cursor_report_owed),
        }
    }

    /// A gate that lets nothing out, for a pass that parses without answering.
    #[must_use]
    pub const fn shut_gate() -> kr_term::lane::LaneGate {
        kr_term::lane::LaneGate {
            paste_open: true,
            backend_handles_paste_interleave: false,
            human_frame_open: true,
            cursor_report_first: false,
        }
    }

    const fn gate_is_open(&self) -> bool {
        !self.framer.paste_open() && self.framer.held_len() == 0
    }

    /// Returns the deadline of a held delimiter prefix, if there is one.
    #[must_use]
    pub fn paste_deadline(&self) -> Option<Instant> {
        self.framer.deadline()
    }

    /// Returns whether a bracketed paste has been started and not yet ended.
    #[must_use]
    pub const fn paste_open(&self) -> bool {
        self.framer.paste_open()
    }

    /// Returns whether the application has asked the terminal for bracketed paste, which is the
    /// one mode in which a paste is told from keys.
    #[must_use]
    pub const fn bracketed_paste_enabled(&self) -> bool {
        self.framer.bracketed_paste_enabled()
    }

    /// Enters the paste of one file's path as the caller's input, and takes no sequence number.
    ///
    /// The caller's own frames are ordered around the paste: a frame it sent before is ahead of
    /// the path in the queue and a frame it sends after carries the position this one was checked
    /// against. Every check of the input the paste needs is made here, in this one hold, and each
    /// refuses with its own words and nothing else: the lease and the holder, the caller's
    /// position, the application's paste mode, a frame of keys that is not finished and a paste
    /// that is not closed. The room, the managed session's gate and the writer's deadline are the
    /// write's own, as for any batch.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::Paste`] with the reason, and what [`Self::accept_entering`] returns
    /// for a session that is closed or whose terminal has gone.
    pub fn paste_path(
        &mut self,
        attachment_id: AttachmentId,
        epoch: u64,
        next_sequence: u64,
        path: &PastePath,
        authority: InputAuthority,
        now: Instant,
    ) -> Result<PasteAccepted> {
        match self.lease.check_write(attachment_id, epoch, next_sequence) {
            Ok(()) => {}
            Err(LeaseRefusal::LeaseLost) => {
                return Err(WorkerError::Paste(PasteReason::TerminalControlChanged));
            }
            Err(LeaseRefusal::OutOfOrder { .. }) => {
                return Err(WorkerError::Paste(PasteReason::KeySequenceChanged));
            }
        }
        if !self.framer.bracketed_paste_enabled() {
            return Err(WorkerError::Paste(PasteReason::PasteModeOff));
        }
        // A frame of the caller's keys that is not finished is a prefix the recogniser holds, and
        // a paste that is not closed is one the caller's own keys opened: the path would land in
        // the middle of either.
        if self.framer.held_len() > 0 || self.framer.paste_open() {
            return Err(WorkerError::Paste(PasteReason::KeyUnfinished));
        }
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let accepted = self
            .accept_entering(
                attachment_id,
                epoch,
                Sequence::CheckOnly(next_sequence),
                Entering::Bytes(path.bytes()),
                authority,
                now,
                None,
                Some(sender),
            )
            .map_err(|refusal| match refusal {
                // A room that is full, and a managed session that takes no external input yet,
                // are both a program that does not read what is sent to it now.
                WorkerError::InputRoomFull { .. } | WorkerError::PreconditionFailed { .. } => {
                    WorkerError::Paste(PasteReason::ProgramNotReading)
                }
                other => other,
            })?;
        Ok(PasteAccepted {
            accepted,
            settled: receiver,
        })
    }

    /// Returns the last prefix the recogniser forwarded because it was held for its deadline, for
    /// this host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub const fn last_expiry(&self) -> Option<crate::input::Expired> {
        self.framer.last_expiry()
    }

    /// Returns whether the session's integration admits bytes from outside it.
    ///
    /// A session with no managed reader always does. A managed one does only once its private
    /// reader and pre-EOF bridge have been authenticated and ABI-checked, and stops again if that
    /// integration is lost.
    fn accepts_external_input(&self) -> bool {
        self.fence
            .as_ref()
            .is_none_or(|driver| driver.phase().accepts_external_input())
    }

    /// Spells key records as the terminal asks for them, within the bound on one write.
    fn spell(&self, keys: &[KeyRecord]) -> Result<Vec<u8>> {
        let limit = kr_protocol::limits::MAX_INPUT_FRAME_LEN;
        let spelled = match self.console.fidelity {
            Fidelity::Records => kr_term::win32::records_within(keys, limit)
                .map_err(|kr_term::win32::TooLong| Refused::TooLong),
            Fidelity::LegacyVt => {
                kr_term::win32::legacy_within(keys, &self.console.keyboard, limit)
            }
        };
        spelled.map_err(|refusal| match refusal {
            Refused::TooLong => {
                WorkerError::InvalidArgument(format!("an input batch is at most {limit} bytes"))
            }
            Refused::Enhanced(negotiated) => WorkerError::InputIncompatible {
                required: crate::projection::describe_keyboard(negotiated),
                offered: "console key records, which this worker can only spell in the ordinary \
                          terminal encoding"
                    .to_owned(),
            },
        })
    }

    /// Accepts ordered input for the pseudo-terminal.
    ///
    /// The bytes are forwarded unchanged. Nothing here decodes, re-encodes or normalises them; the
    /// only thing the domain tracks is where a bracketed paste begins and ends.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::LeaseLost`] for a stale epoch or a caller that does not hold the
    /// lease, and an invalid-argument failure when the sequence does not follow.
    pub(crate) fn accept(
        &mut self,
        attachment_id: AttachmentId,
        epoch: u64,
        sequence: u64,
        bytes: &[u8],
        authority: InputAuthority,
        now: Instant,
    ) -> Result<Accepted> {
        self.accept_entering(
            attachment_id,
            epoch,
            Sequence::Take(sequence),
            Entering::Bytes(bytes),
            authority,
            now,
            None,
            None,
        )
    }

    /// Accepts ordered input that is either bytes or key records.
    ///
    /// Key records are spelled here, under the lock that accepts them, as the session's terminal
    /// asks for them, and what comes out is handed on exactly as bytes are. The lease and the
    /// sequence are checked first and the spelling second, and everything that can refuse a write
    /// comes before the write takes its sequence number: a write refused for being too long, for an
    /// encoding that key records cannot express, for want of room or because the managed session is
    /// not yet taking input takes no number, and the same one is accepted when it is offered again.
    ///
    /// A frame of a lane (`lane` names it and the request it answers) is also refused when the
    /// lane or its parent has ended, and its claim is paid by the lane's reservation alone: a claim
    /// above what is reserved is a breach of the credit the worker gave, nothing is accepted, the
    /// refusal is queued on the lane and the lane ends behind it, all in this hold.
    ///
    /// # Errors
    ///
    /// Returns what [`Self::accept`] returns, [`WorkerError::InvalidArgument`] when the spelling is
    /// longer than one input frame may carry, [`WorkerError::InputIncompatible`] while the
    /// application has negotiated an encoding that legacy input cannot express,
    /// [`WorkerError::InputRoomFull`] when what waits for the terminal leaves no room for the write,
    /// and [`WorkerError::PreconditionFailed`] while a managed session takes no external input.
    /// None of them takes the write's sequence number.
    ///
    /// A write entered with [`Sequence::CheckOnly`] is checked against the stream's next position
    /// as every write is, and leaves the position where it was. `settled`, when there is one, goes
    /// with the batch this write forwards, and the terminal's writer says through it what became of
    /// that batch.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn accept_entering(
        &mut self,
        attachment_id: AttachmentId,
        epoch: u64,
        sequence: Sequence,
        entering: Entering<'_>,
        authority: InputAuthority,
        now: Instant,
        lane: Option<LaneFrame>,
        settled: Option<Settled>,
    ) -> Result<Accepted> {
        let authority_deadline_boot_ms = authority.boot_ms;
        if !self.state.accepts_input() {
            return Err(WorkerError::SessionClosed);
        }
        // A terminal that has gone takes nothing, and an acknowledgement here would say the
        // opposite. The session itself is still open - what happened to the shell is the child
        // monitor's question, not this one's - so this is the resource it is rather than a closure.
        if self.writer.terminal_gone.load(Ordering::Acquire) {
            return Err(WorkerError::ResourceUnavailable {
                detail: "this session's terminal has gone, so nothing can be written to it"
                    .to_owned(),
            });
        }
        // Every refusal comes before the frame takes its sequence number. A frame that is refused
        // has been accepted by nobody, so the same number is the one the next try carries, and the
        // client that offers it again once there is room has not lost its place in the stream.
        // Spelling comes after the lease check, so a caller that holds nothing spells nothing.
        lease_refusal(
            self.lease
                .check_write(attachment_id, epoch, sequence.write_position()),
        )?;
        let spelled;
        let bytes: &[u8] = match entering {
            Entering::Bytes(bytes) => bytes,
            Entering::Keys(keys) => {
                spelled = self.spell(keys)?;
                &spelled
            }
        };
        // The room is checked before the recogniser is fed, so a refused frame leaves the framing
        // exactly as it was: what is refused is the whole frame, not part of it. What the frame
        // claims is what the worker will hold for it, which is the bytes it spells and not the
        // size it came in, and a push can also release a prefix the recogniser was holding, which
        // is why the claim is a little longer than the frame.
        let claim = Cost::claimed_by(bytes.len());
        let window = match lane {
            // A frame of the window's lane is admitted by its claim against what is reserved and
            // by nothing else: it spends the reservation, so running `admit` as well would count
            // the claim twice, and at a full room it would refuse the frame the credit was given
            // for.
            Some(frame) => Some(self.lane_admission(frame, epoch, claim)?),
            None => {
                // Every other write, a local client's or a frame of an epoch the lease check
                // would have refused, is admitted against everything the room has committed.
                admit(self.committed(), claim)
                    .map_err(|bound| WorkerError::InputRoomFull { bound })?;
                None
            }
        };
        if !self.accepts_external_input() {
            // Section 7 paragraph 4: in managed mode nothing external reaches the terminal until
            // the private reader and pre-EOF bridge are authenticated and ABI-checked. The refusal
            // is decided before the recogniser is fed, so a refused frame leaves no half-open paste
            // behind it and no prefix waiting on a timer.
            return Err(unauthenticated());
        }
        // The frame is accepted from here. Its bytes enter the recogniser, which cannot take them
        // back, so a second offer of the same number would put them in twice. The one refusal that
        // can still follow is the root editor's machine saying that the session is closing, which
        // takes no more input from anybody, so the number it spends is never offered again. The
        // check above ran in this same hold of the domain, so the number is the one expected. A
        // write that is checked only takes no number: the caller's next frame carries it.
        if let Sequence::Take(position) = sequence {
            lease_refusal(self.lease.accept_write(attachment_id, epoch, position))?;
        }
        let gate_was_open = self.gate_is_open();
        let outcome = self.framer.push(bytes, now);
        // What this write is charged now is the one entry it forwards, whether the queue or the
        // machine holds it; the rest of its claim is promised, for the later entry of a prefix the
        // recogniser holds back. Every piece of the write carries the guard, and the claim returns
        // when the last of them is done with.
        let charged = if outcome.forward.is_empty() {
            Cost::default()
        } else {
            Cost {
                frames: 1,
                bytes: outcome.forward.len(),
            }
        };
        let window = window.inspect(|_| {
            if let Some(window) = self.window.as_mut() {
                window.reserved = window.reserved.minus(claim);
            }
        });
        let guard = ClaimGuard::new(&self.writer.room, claim, charged, window);
        let mut owed = Vec::new();
        // The recogniser can hold bytes back, so what this push forwards may carry bytes an
        // earlier write handed over. Whichever authority ends first is the one that decides: an
        // earlier write's deadline never gets extended by a later write, and a later write's
        // never gets extended by an earlier one.
        let admitted = tightest(self.held_input_deadline, authority_deadline_boot_ms);
        let admitted_utc = tightest(self.held_input_utc_deadline, authority.utc_ms);
        if !outcome.forward.is_empty() {
            // The framer's own state after the push is what these bytes leave the application in,
            // because `forward` carries every delimiter the push completed and no part of one it
            // did not. Whether a start is among them is the separate question the writer asks when
            // it has delivered only part of the batch.
            let paste = PasteTransition {
                delimiters: outcome.delimiters.clone(),
            };
            let batch = InputBatch::Lease {
                epoch,
                bytes: outcome.forward.clone(),
                paste,
                authority_deadline_boot_ms: admitted,
                authority_utc_deadline_ms: admitted_utc,
            };
            self.offer(
                attachment_id,
                epoch,
                Carried::guarded(batch, Some(Arc::clone(&guard))).awaited(settled),
                &mut owed,
            )?;
        }
        // What is still held is a suffix of the prefix that was held and the bytes this write
        // added. Longer than this write means it still carries bytes an earlier one handed over,
        // and then the earlier authority is part of it; no longer than this write means every
        // byte in it is this write's, and an earlier deadline has nothing to do with it. Nothing
        // held means nothing to fence later.
        // The prefix is paid for by this write's claim, which is longer than any prefix: the guard
        // of an earlier write that left bytes in it is let go.
        // Set after the offer. The offer can refuse here only with the root editor's machine saying
        // the session is closing, which takes no more input from anybody: a prefix left in the
        // recogniser meets the same refusal when its timer releases it, and its claim goes back
        // with it.
        self.held_guard = (outcome.held > 0).then(|| Arc::clone(&guard));
        self.held_input_deadline = if outcome.held == 0 {
            None
        } else if outcome.held > bytes.len() {
            admitted
        } else {
            authority_deadline_boot_ms
        };
        self.held_input_utc_deadline = if outcome.held == 0 {
            None
        } else if outcome.held > bytes.len() {
            admitted_utc
        } else {
            authority.utc_ms
        };
        // A paste that has just closed, or a frame that has just completed, opens the gate the
        // response lane was waiting on. An application that asked a question during one of those
        // and then sat still would otherwise wait for its answer until the next byte of output.
        Ok(Accepted {
            accepted: InputAccepted {
                forwarded_bytes: outcome.forward.len() as u64,
                held_prefix_bytes: outcome.held as u64,
                deadline: outcome.deadline,
            },
            owed,
            opened_the_gate: !gate_was_open && self.gate_is_open(),
        })
    }

    /// Offers one batch of a client's bytes to the terminal.
    ///
    /// Every client byte goes through here, whether it arrived in a frame or was released by the
    /// paste recogniser's own timer. A managed session asks the root editor's machine what becomes
    /// of it: written now, held for at most 250 ms while a reader transition resolves, or dropped
    /// because its lease has moved. Queueing one of them anywhere else would let a later byte reach
    /// the application in front of an earlier one the machine is still holding.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::SessionClosed`] when the machine refuses the batch outright.
    fn offer(
        &mut self,
        attachment_id: AttachmentId,
        epoch: u64,
        batch: Carried,
        owed: &mut Vec<Step>,
    ) -> Result<()> {
        let Some(driver) = self.fence.as_mut() else {
            self.queue_carried_at(self.pending.len(), batch);
            return Ok(());
        };
        if !driver.phase().accepts_external_input() {
            // The same gate again, for the bytes that reach this path without passing through a
            // frame: a prefix the recogniser's own timer released, or one a mode change let go of.
            // Those were accepted while the integration was authenticated and may arrive after a
            // loss took the phase back, and the terminal is owed no external byte after that.
            return Err(unauthenticated());
        }
        let effects = driver.input_arrived(attachment_id, InputLeaseEpoch::new(epoch), batch);
        if effects.input_refused.is_some() {
            return Err(WorkerError::SessionClosed);
        }
        owed.extend(self.apply_effects(effects).owed);
        Ok(())
    }

    /// Forwards a held delimiter prefix whose deadline has passed.
    ///
    /// The timer runs whether or not more input arrives, so a lone Escape is never waiting for
    /// another keystroke. Returns how many bytes were forwarded, and the steps that need the
    /// session.
    pub(crate) fn expire_paste_prefix(&mut self, now: Instant) -> (usize, Vec<Step>) {
        let epoch = self.lease.epoch();
        let mut owed = Vec::new();
        let expired = match self.framer.expire(now) {
            Some(bytes) if !bytes.is_empty() => {
                let len = bytes.len();
                // The prefix was accepted when it arrived and counted against the budget then, so
                // it goes through whatever the budget says now: forwarding it unchanged is what
                // the recogniser promised, and it is at most one delimiter long. It still goes
                // through the machine, because a reader transition that is holding what came before
                // it must hold this too, and it still carries the authority it was accepted under.
                // The prefix's guard goes with it into the batch, or is dropped with the prefix
                // when nothing holds the keys.
                let guard = self.held_guard.take();
                if let Some(holder) = self.lease.holder() {
                    let _ = self.offer(
                        holder,
                        epoch,
                        Carried::guarded(
                            InputBatch::Lease {
                                epoch,
                                bytes,
                                paste: PasteTransition::default(),
                                authority_deadline_boot_ms: self.held_input_deadline,
                                authority_utc_deadline_ms: self.held_input_utc_deadline,
                            },
                            guard,
                        ),
                        &mut owed,
                    );
                }
                self.held_input_deadline = None;
                self.held_input_utc_deadline = None;
                len
            }
            _ => 0,
        };
        (expired, owed)
    }

    /// Records that the application has enabled or disabled bracketed-paste mode.
    ///
    /// Turning it off with a mere delimiter prefix held releases those bytes at once: the framing
    /// they were being held for no longer exists, so waiting out a deadline that now guards nothing
    /// would delay a keystroke for no reason. A prefix held inside an open paste keeps waiting,
    /// because that paste still has to be closed before another actor writes.
    ///
    /// Returns the steps that need the session, and whether a prefix was forwarded, which closes a
    /// frame that was open and so opens the gate the response lane was waiting on.
    pub(crate) fn set_bracketed_paste(&mut self, enabled: bool) -> (Vec<Step>, bool) {
        let released = self.framer.set_bracketed_paste(enabled);
        self.release_prefix(released)
    }

    /// Records what the console's key records are spelled as from now on.
    pub(crate) fn set_console_input(&mut self, console: ConsoleInput) {
        self.console = console;
    }

    /// Queues bytes the recogniser has stopped holding, under the lease that sent them.
    fn release_prefix(&mut self, released: Vec<u8>) -> (Vec<Step>, bool) {
        let mut owed = Vec::new();
        if released.is_empty() {
            return (owed, false);
        }
        let Some(holder) = self.lease.holder() else {
            // Nothing holds the keys, so these bytes belong to a lease that has ended and went
            // with it. Writing them now would put an ended actor's input in front of the next one.
            self.held_input_deadline = None;
            self.held_input_utc_deadline = None;
            self.held_guard = None;
            return (owed, false);
        };
        let epoch = self.lease.epoch();
        let guard = self.held_guard.take();
        let _ = self.offer(
            holder,
            epoch,
            Carried::guarded(
                InputBatch::Lease {
                    epoch,
                    bytes: released,
                    paste: PasteTransition::default(),
                    authority_deadline_boot_ms: self.held_input_deadline,
                    authority_utc_deadline_ms: self.held_input_utc_deadline,
                },
                guard,
            ),
            &mut owed,
        );
        self.held_input_deadline = None;
        self.held_input_utc_deadline = None;
        (owed, true)
    }

    // -----------------------------------------------------------------------------------------
    // The root editor's machine.
    // -----------------------------------------------------------------------------------------

    /// Installs the root-editor driver this session was created with.
    pub(crate) fn install_fence(&mut self, mut driver: FenceDriver) {
        driver.watch_unwritten_replies(Arc::clone(&self.writer.unwritten_replies));
        self.fence = Some(driver);
    }

    /// Returns the root-editor driver, for a managed session.
    #[must_use]
    pub const fn fence(&self) -> Option<&FenceDriver> {
        self.fence.as_ref()
    }

    /// Returns the root-editor driver for a stimulus.
    pub(crate) const fn fence_mut(&mut self) -> Option<&mut FenceDriver> {
        self.fence.as_mut()
    }

    /// Returns the last completed takeover receipt.
    #[must_use]
    pub const fn last_takeover_receipt(&self) -> Option<TakeoverReceipt> {
        self.takeover_receipt
    }

    /// Registers a caller waiting for a launch the reader is deciding.
    pub(crate) fn register_launch(
        &mut self,
        transaction: LaunchTransactionId,
    ) -> tokio::sync::oneshot::Receiver<crate::fence::driver::LaunchAnswer> {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        self.launches.insert(transaction, sender);
        receiver
    }

    /// Forgets a caller that is no longer waiting.
    pub(crate) fn forget_launch(&mut self, transaction: LaunchTransactionId) {
        self.launches.remove(&transaction);
    }

    /// Returns how many callers wait for a launch the reader is deciding, for a managed session.
    #[must_use]
    pub fn outstanding_launches(&self) -> Option<u64> {
        self.fence.as_ref().map(|_| self.launches.len() as u64)
    }

    /// Says what stands between a caller and a launch at the root editor, for a managed session.
    ///
    /// `None` for a session with no managed root editor. Bytes the paste recogniser has accepted
    /// from a client and still holds, a lone Escape that may begin a paste delimiter among them,
    /// have not reached the machine, so they are counted here: the editor will see them.
    #[must_use]
    pub fn launch_standing(&self) -> Option<LaunchStanding> {
        let standing = self.fence.as_ref()?.launch_standing();
        Some(match standing {
            LaunchStanding::Fenced(mut editor) => {
                editor.changed |= !self.gate_is_open();
                LaunchStanding::Fenced(editor)
            }
            other => other,
        })
    }

    /// Returns the commands a reader installed after their transaction had been revoked.
    #[must_use]
    pub fn late_installations(&self) -> &[kr_protocol::root::ShellLaunchResult] {
        &self.late_installations
    }

    /// Sends one frame to the bridge.
    pub(crate) fn send(&self, frame: Outbound) {
        if let Some(driver) = self.fence.as_ref() {
            driver.send(frame);
        }
    }

    /// Answers the caller waiting on one launch, and says what the answer was.
    pub(crate) fn answer_launch(
        &mut self,
        transaction: LaunchTransactionId,
        answer: crate::fence::driver::LaunchAnswer,
        outcome: &mut FenceOutcome,
    ) {
        // Every caller waiting for one of these is answered here, on the step that produced the
        // answer. A closure, a lost bridge and a reader's decision all reach this line.
        if let Some(sender) = self.launches.remove(&transaction) {
            let _ = sender.send(answer.clone());
        }
        outcome.launch_answers.push((transaction, answer));
    }

    /// Tells the root editor's machine that the lease has moved.
    ///
    /// The change has already happened; what this decides is what becomes of the input the previous
    /// holder had sent and whether a fence exchange starts. A session with no managed editor has
    /// nothing to tell. Returns the count to report as discarded, and the steps that need the
    /// session.
    pub(crate) fn note_lease_change(&mut self, discarded_bytes: u64) -> (u64, Vec<Step>) {
        let lease = self.lease_view();
        let Some(driver) = self.fence.as_mut() else {
            self.settle_ending(0);
            return (discarded_bytes, Vec::new());
        };
        let effects = driver.lease_changed(
            lease,
            discarded_bytes,
            kr_protocol::root::FenceId::new(kr_ipc::new_uuid()),
        );
        let applied = self.apply_effects(effects);
        let total = applied
            .outcome
            .lease_acknowledged
            .map_or(discarded_bytes, |acknowledgement| {
                acknowledgement.discarded_bytes.get()
            });
        // What the machine held for the ended lease is the part of the total that the caller did
        // not already count.
        self.settle_ending(total.saturating_sub(discarded_bytes));
        (total, applied.owed)
    }

    /// Carries out what one stimulus left for the input domain to do.
    ///
    /// One pass over the machine's own action list, front to back, carrying out each step where the
    /// machine put it. Nothing is grouped and nothing is reordered: a fence goes to the bridge
    /// before the input it lets go of is queued, held input is released before the `editor_busy`
    /// event that explains why it waited, and a launch is revoked before the interrupt that revoked
    /// it. The fence and the input travel on two writers, so the queue also records where the
    /// fence was published, and nothing behind that point leaves it until the bridge's writer has
    /// written the fence.
    ///
    /// The steps that need the session are handed back. An `editor_busy` event is handed back
    /// alone: it only tells a subscriber what happened, and no step behind it waits for it, so the
    /// bytes the machine ordered after it are queued now. A keystroke that expires a hold would
    /// otherwise leave its own bytes behind the session, and the next keystroke would pass them.
    /// The removal of an attachment, the interrupt and the answer to a command hook are handed back
    /// with every step the machine ordered after them, so that the session carries them out in the
    /// machine's order: a detach is acknowledged only once its attachment is gone. The stimuli a
    /// keystroke and the recogniser's timer make never order one of those.
    pub(crate) fn apply_effects(&mut self, effects: Effects) -> Applied {
        self.held_input_bytes = self
            .held_input_bytes
            .saturating_add(effects.held_added)
            .saturating_sub(effects.held_removed);
        let unacknowledged = effects.unacknowledged_discard();
        if unacknowledged > 0 {
            // Input this session accepted and never delivered, with no answer to report it in. It
            // is carried until an acquire has somewhere to put it. A lease change *does* have an
            // answer, and its own acknowledgement carries the total, so it is not counted twice.
            self.carry_bytes(unacknowledged);
        }
        let mut applied = Applied {
            outcome: FenceOutcome {
                acceptance: effects.acceptance,
                lease_acknowledged: effects.lease_acknowledged,
                close_session: effects.close_session,
                ..FenceOutcome::default()
            },
            // What an earlier keystroke or pass of the timer left for the session goes first: the
            // machine produced it first. A caller that is a keystroke or the timer leaves the
            // whole list again, in the same order, in the same hold.
            owed: std::mem::take(&mut self.owed),
        };
        // Set by the first step that later steps must wait for.
        let mut behind_a_session_step = false;
        for step in effects.steps {
            let mut step = if behind_a_session_step {
                self.counted(step)
            } else {
                match self.carry_out_step(step, &mut applied.outcome) {
                    Ok(()) => continue,
                    Err(step) => {
                        behind_a_session_step = !matches!(step, Step::EditorBusy(_));
                        step
                    }
                }
            };
            if let Step::RemoveAttachment {
                attachment,
                discarded,
            } = &mut step
            {
                // An attachment that is going is not typed at from this moment, whoever else
                // takes the domain before the session removes it.
                self.capabilities.remove(attachment);
                // The delimiter prefix the recogniser holds for the holder is taken in this hold,
                // with the keys the machine dropped, so that the recogniser's timer cannot
                // forward it before the session removes the attachment: the machine would discard
                // it as an old lease's key and the end's notice would leave it out. It is the
                // removal's share and, as the machine's share is, carried to the next acquire
                // once.
                if self.lease.holder() == Some(*attachment) {
                    let prefix = self.take_held_prefix();
                    self.carry_bytes(prefix);
                    *discarded = discarded.saturating_add(prefix);
                }
            }
            applied.owed.push(step);
        }
        applied
    }

    /// Carries out what the machine did when the holder's lease ended with the holder's removal
    /// or the session's close, and tells the ending that the lease began what the machine
    /// discarded.
    ///
    /// The machine drops the keys it held for that holder without a lease change to acknowledge
    /// them, so [`Self::apply_effects`] only carries them to the next acquire. They are part of
    /// what the end discarded all the same: the end's count has them once, here, and the carried
    /// count has them once, there.
    pub(crate) fn apply_effects_at_an_end(&mut self, effects: Effects) -> Applied {
        let discarded = effects.unacknowledged_discard();
        let applied = self.apply_effects(effects);
        self.count_in_ending(discarded);
        applied
    }

    /// Adds to the ending that this hold began what the machine discarded of the ended lease's
    /// keys, which the carried count already holds.
    pub(crate) fn count_in_ending(&mut self, discarded: u64) {
        if let Some(ending) = self.ending.as_mut() {
            ending.fenced = ending.fenced.saturating_add(discarded);
        }
    }

    /// Counts what a step the session will carry out later holds, from now.
    ///
    /// A batch the machine released stops being counted in its hold in the same breath, so one
    /// that waits behind a step of the session's is charged here, where it would otherwise be
    /// counted nowhere until the session queues it.
    fn counted(&self, mut step: Step) -> Step {
        if let Step::Write(carried) = &mut step {
            self.start_debt(carried);
        }
        step
    }

    /// Carries out one step of the machine's action list that the input domain can, and hands the
    /// step back when it needs the session.
    ///
    /// # Errors
    ///
    /// Returns the step itself when it is an `editor_busy` event, the removal of an attachment, an
    /// interrupt of the foreground process group or the answer to a command hook, which need the
    /// session.
    #[allow(clippy::result_large_err)]
    pub(crate) fn carry_out_step(
        &mut self,
        step: Step,
        outcome: &mut FenceOutcome,
    ) -> std::result::Result<(), Step> {
        match step {
            Step::Write(batch) => self.queue_carried_at(self.pending.len(), batch),
            Step::Publish(fence) => {
                if let Some(frame) = self
                    .fence
                    .as_mut()
                    .and_then(|driver| driver.publish(*fence))
                {
                    self.pending.push_back(Queued::Fence(frame));
                }
            }
            Step::Receipt(receipt) => {
                self.takeover_receipt = Some(receipt);
                outcome.receipts.push(receipt);
            }
            Step::LateInstallation(result) => self.late_installations.push(*result),
            Step::Launch(transaction, answer) => {
                self.answer_launch(transaction, *answer, outcome);
            }
            Step::Send(frame) => self.send(frame),
            step @ (Step::EditorBusy(_)
            | Step::RemoveAttachment { .. }
            | Step::Interrupt(_)
            | Step::CommandHook(..)) => return Err(step),
        }
        Ok(())
    }
}

/// The input lane: its registry, its window and the top-up.
impl InputDomain {
    /// Binds a lane for an attachment under its parent connection, in one hold of the domain.
    ///
    /// The bind refuses when the parent's withdrawal has begun and not ended (the mark), and when
    /// `parent_live` says the parent no longer owns the attachment or has been withdrawn. Both are
    /// read inside this hold, so a lane bound between the first step of a withdrawal and its last
    /// starts refused rather than live. Nothing here refuses a bind by closing it with a frame:
    /// the worker closes the link.
    ///
    /// A lane that binds after its attachment holds the lease gets its window in this same hold,
    /// for the current epoch, and the answer carries it. A newer lane of the same attachment
    /// replaces the older, whose queue is closed, and takes over the window with its outstanding
    /// claims, so the epoch is not reserved twice. The answer is the first frame in the lane's
    /// queue, ahead of any credit that follows it.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::PermissionDenied`] when the parent is being withdrawn, and what
    /// `parent_live` returns when it refuses.
    pub fn bind_lane(
        &mut self,
        attachment_id: AttachmentId,
        parent: ConnectionId,
        parent_live: impl FnOnce() -> Result<()>,
    ) -> Result<BoundLane> {
        if self.parents_closed.contains(&parent) {
            return Err(WorkerError::PermissionDenied {
                detail: "the connection this lane belongs to is being withdrawn".to_owned(),
            });
        }
        parent_live()?;
        let id = LaneId(self.next_lane);
        self.next_lane += 1;
        let older: Vec<LaneId> = self
            .lanes
            .iter()
            .filter(|(_, lane)| lane.attachment_id == attachment_id)
            .map(|(id, _)| *id)
            .collect();
        let mut replaced = Vec::new();
        for old in older {
            if let Some(lane) = self.lanes.remove(&old) {
                lane.queue.close();
                replaced.push(lane.queue);
            }
            if let Some(window) = self.window.as_mut().filter(|window| window.lane == old) {
                window.lane = id;
            }
        }
        let queue = Arc::new(LaneQueue::default());
        self.lanes.insert(
            id,
            Lane {
                attachment_id,
                parent,
                parent_ok: true,
                queue: Arc::clone(&queue),
            },
        );
        let holder = self.lease.holder() == Some(attachment_id);
        if holder && self.window.is_none() {
            self.start_window(id);
        }
        let granted = self
            .window
            .as_ref()
            .filter(|_| holder)
            .map_or_else(Cost::default, |window| window.reserved);
        let ready = InputLaneReady {
            epoch: InputLeaseEpoch::new(self.lease.epoch()),
            holder,
            frames: u32::try_from(granted.frames).unwrap_or(u32::MAX),
            bytes: U64::new(granted.bytes as u64),
        };
        queue.push_frame(ControlFrame::InputLaneReady(ready.clone()));
        Ok(BoundLane {
            id,
            queue,
            ready,
            replaced,
        })
    }

    /// The first step of a parent's withdrawal: marks it, refuses every frame of its lanes from
    /// now, ends their windows and tells their links to close.
    pub fn close_parent(&mut self, parent: ConnectionId) {
        self.parents_closed.insert(parent);
        let ended: Vec<LaneId> = self
            .lanes
            .iter_mut()
            .filter(|(_, lane)| lane.parent == parent)
            .map(|(id, lane)| {
                lane.parent_ok = false;
                lane.queue.close();
                *id
            })
            .collect();
        if self
            .window
            .as_ref()
            .is_some_and(|window| ended.contains(&window.lane))
        {
            self.window = None;
        }
    }

    /// The last step of a parent's withdrawal, after its latch is set: the mark is gone, because
    /// from here the latch alone refuses a bind.
    pub fn parent_withdrawn(&mut self, parent: ConnectionId) {
        self.parents_closed.remove(&parent);
    }

    /// Ends a lane: its frames are refused, its window returns to the room and its link closes.
    /// The claims of frames already accepted stay with their guards until the writer is done.
    pub fn end_lane(&mut self, id: LaneId) {
        if let Some(lane) = self.lanes.remove(&id) {
            lane.queue.close();
        }
        if self.window.as_ref().is_some_and(|window| window.lane == id) {
            self.window = None;
            // What the window kept back is room for the answers that wait in the lane, and the end
            // of a lane is followed by no pass of the pump when the link ends by itself or the
            // lane breaches its credit.
            self.writer.room.wake_pump_if_replies_wait();
        }
    }

    /// Returns the attachment a lane carries the typing of.
    #[must_use]
    pub fn lane_attachment(&self, id: LaneId) -> Option<AttachmentId> {
        self.lanes.get(&id).map(|lane| lane.attachment_id)
    }

    /// Returns how many lanes are bound.
    #[must_use]
    pub fn lane_count(&self) -> usize {
        self.lanes.len()
    }

    /// Returns how many frames wait in the queues of all lanes, for this host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn queued_lane_frames(&self) -> usize {
        self.lanes.values().map(|lane| lane.queue.queued()).sum()
    }

    /// Queues a frame on a lane behind everything already queued there. The answer to a lane's
    /// `input.write` goes through here, in the hold that accepted the frame, so that the notice
    /// that an epoch ended cannot overtake the answers of that epoch.
    pub fn lane_answer(&self, id: LaneId, frame: ControlFrame) {
        if let Some(lane) = self.lanes.get(&id) {
            lane.queue.push_frame(frame);
        }
    }

    /// Admits a frame of a lane against the window, and returns the counter of that window.
    ///
    /// A frame whose claim is beyond the window's credit is a breach: its refusal is queued on the
    /// lane first and the lane's removal closes the queue behind it, so the host reads why its link
    /// ended.
    fn lane_admission(
        &mut self,
        frame: LaneFrame,
        epoch: u64,
        claim: Cost,
    ) -> Result<Arc<Outstanding>> {
        let id = frame.lane;
        if !self.lanes.get(&id).is_some_and(|lane| lane.parent_ok) {
            return Err(WorkerError::PermissionDenied {
                detail: "this input lane has ended".to_owned(),
            });
        }
        let Some(window) = self
            .window
            .as_ref()
            .filter(|window| window.lane == id && window.epoch == epoch)
        else {
            // The lease check has passed, so the lane's view holds the keys and has the window. A
            // lane that does not is not the one the lease names.
            return Err(WorkerError::LeaseLost);
        };
        if !claim.within(window.reserved) {
            let breach = WorkerError::ResourceUnavailable {
                detail: "lane credit breach: a frame claimed more than the worker's credit"
                    .to_owned(),
            };
            self.lane_answer(
                id,
                ControlFrame::Response(Response {
                    request_id: frame.request_id,
                    outcome: Outcome::Error(breach.to_protocol_error()),
                }),
            );
            self.end_lane(id);
            return Err(breach);
        }
        Ok(Arc::clone(&window.outstanding))
    }

    /// Starts the window of a lane for the current epoch with what the room has free.
    fn start_window(&mut self, lane: LaneId) {
        let free = ROOM.minus(self.committed());
        self.window = Some(Window {
            lane,
            epoch: self.lease.epoch(),
            reserved: LANE_WINDOW.least(free),
            outstanding: Arc::new(Outstanding::default()),
        });
    }

    /// Checks the position a dependent request of `attachment_id` names: the typing it must come
    /// after has been accepted. A request makes the check before anything is recorded or done, and
    /// the action makes it again in its own hold, so no frame of the epoch is accepted between the
    /// last check and the action.
    ///
    /// The barrier names the requester's own attachment, and a barrier that names another is
    /// refused whatever its position: a request orders itself after its own typing and no one
    /// else's. The position is consulted only while its epoch is the current one and its
    /// attachment holds the lease. After a takeover the old epoch accepts no more frames, so there
    /// is nothing left to order and the request goes on to the checks of its own.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::InvalidArgument`] when the barrier names another attachment, and
    /// [`WorkerError::PreconditionFailed`] when the epoch is live and fewer frames of it have been
    /// accepted than the barrier counts.
    pub(crate) fn check_position(
        &self,
        attachment_id: AttachmentId,
        barrier: &InputBarrier,
    ) -> Result<()> {
        if barrier.attachment_id != attachment_id {
            return Err(WorkerError::InvalidArgument(
                POSITION_NAMES_ANOTHER.to_owned(),
            ));
        }
        if barrier.epoch.get() != self.lease.epoch()
            || self.lease.holder() != Some(barrier.attachment_id)
            || self.lease.next_sequence() >= barrier.count.get()
        {
            return Ok(());
        }
        Err(WorkerError::PreconditionFailed {
            detail: POSITION_NOT_REACHED.to_owned(),
        })
    }

    /// Checks the barrier of a launch: its attachment holds the lease at the barrier's epoch, and
    /// then its position has been reached.
    ///
    /// # Errors
    ///
    /// Returns [`WorkerError::LeaseLost`] when the barrier's attachment is not the holder or the
    /// epoch is not the current one, and [`WorkerError::PreconditionFailed`] as
    /// [`Self::check_position`] does.
    pub(crate) fn check_launch_barrier(&self, barrier: &InputBarrier) -> Result<()> {
        if self.lease.holder() != Some(barrier.attachment_id)
            || self.lease.epoch() != barrier.epoch.get()
        {
            return Err(WorkerError::LeaseLost);
        }
        self.check_position(barrier.attachment_id, barrier)
    }

    /// Tells the lane of `attachment_id` that the worker has dealt with the launch the client
    /// numbered `launch`: the fence holds the keys typed after it, or nothing is left to order.
    /// It is queued behind every answer already queued on that lane, in the hold of the launch.
    pub(crate) fn launch_handled(&self, attachment_id: AttachmentId, launch: u32) {
        if let Some(lane) = self
            .lanes
            .values()
            .find(|lane| lane.attachment_id == attachment_id && lane.parent_ok)
        {
            lane.queue
                .push_frame(ControlFrame::Event(ControlEvent::InputLaunchReserved(
                    LaneLaunch {
                        attachment_id,
                        launch,
                    },
                )));
        }
    }

    /// Says that the epoch whose window ended is over, with what the end has discarded, to the
    /// lane that spent the window. Nothing of one epoch is charged to the other.
    fn announce_end(&self, ending: &Ending) {
        let Some((lane, epoch)) = ending.window else {
            return;
        };
        if let Some(lane) = self.lanes.get(&lane) {
            let epoch = InputLeaseEpoch::new(epoch);
            lane.queue.push_window(LaneWindow {
                epoch,
                holder: false,
                frames: 0,
                bytes: U64::new(0),
                ended: Nullable::some(LaneEnded {
                    epoch,
                    fenced_bytes: U64::new(ending.fenced),
                }),
            });
        }
    }

    /// Completes the ending the hold began: `held` is what the root editor's machine held for the
    /// ended lease and discarded. The old lane is told first, then the new holder's lane, if it
    /// has one, gets the window of the new epoch.
    pub(crate) fn settle_ending(&mut self, held: u64) {
        let Some(mut ending) = self.ending.take() else {
            return;
        };
        ending.fenced = ending.fenced.saturating_add(held);
        self.announce_end(&ending);
        self.start_next_window();
    }

    /// Settles an ending that no site kept open, as the end of the hold requires.
    fn settle_ending_if_due(&mut self) {
        if self.ending.as_ref().is_some_and(|ending| !ending.deferred) {
            self.settle_ending(0);
        }
    }

    /// Keeps the ending of this hold open past the end of the hold, for the count that the caller
    /// completes in its next one.
    pub(crate) fn defer_ending(&mut self) {
        if let Some(ending) = self.ending.as_mut() {
            ending.deferred = true;
        }
    }

    /// Starts the window of the lease's new holder, if its attachment has a bound lane.
    fn start_next_window(&mut self) {
        let Some(holder) = self.lease.holder() else {
            return;
        };
        let Some(id) = self
            .lanes
            .iter()
            .find(|(_, lane)| lane.attachment_id == holder && lane.parent_ok)
            .map(|(id, _)| *id)
        else {
            return;
        };
        self.start_window(id);
        if let (Some(window), Some(lane)) = (self.window.as_ref(), self.lanes.get(&id)) {
            lane.queue.push_window(LaneWindow {
                epoch: InputLeaseEpoch::new(window.epoch),
                holder: true,
                frames: u32::try_from(window.reserved.frames).unwrap_or(u32::MAX),
                bytes: U64::new(window.reserved.bytes as u64),
                ended: Nullable::null(),
            });
        }
    }

    /// Tops the window up: the request is taken before the counters are read, so a give-back that
    /// lands after the read asks again.
    pub fn top_up(&mut self) {
        let _ = self.writer.room.topup().take();
        self.top_up_taken();
    }

    /// Tops the window up once the request has been taken.
    ///
    /// The window is meant to hold `LANE_WINDOW` less the claims still outstanding. What is
    /// reserved moves up to that, by as much as the room has free, and the difference is credit
    /// for the host, queued in this hold behind everything queued before it. Nothing is added
    /// except through here, so the reservation cannot pass the bound.
    fn top_up_taken(&mut self) {
        let free = ROOM.minus(self.committed());
        let Some(window) = self.window.as_mut() else {
            return;
        };
        let target = LANE_WINDOW.minus(window.outstanding.get());
        let add = target.minus(window.reserved).least(free);
        if add == Cost::default() {
            return;
        }
        window.reserved = window.reserved.plus(add);
        let epoch = InputLeaseEpoch::new(window.epoch);
        let lane = window.lane;
        if let Some(lane) = self.lanes.get(&lane) {
            lane.queue.push_credit(LaneCredit {
                epoch,
                frames: u32::try_from(add.frames).unwrap_or(u32::MAX),
                bytes: U64::new(add.bytes as u64),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::PASTE_END;
    use kr_protocol::ids::SessionId;

    fn domain() -> InputDomain {
        InputDomain::new(SessionId::new(kr_ipc::new_uuid()))
    }

    /// What the domain would hand the writer, as plain batches.
    fn taken(input: &mut InputDomain) -> Vec<InputBatch> {
        input
            .take_pending()
            .into_iter()
            .map(Carried::into_batch)
            .collect()
    }

    fn batch(bytes: &[u8]) -> InputBatch {
        InputBatch::Reply {
            bytes: bytes.to_vec(),
            expires_at_ms: None,
        }
    }

    /// The machine's order is the contract's: a step that needs the session is carried out by the
    /// session, and so is everything the machine ordered after it, so nothing runs ahead of what
    /// the machine put before it. What came before it is carried out here, in order.
    #[test]
    fn nothing_the_machine_ordered_after_a_session_step_is_carried_out_ahead_of_it() {
        let mut input = domain();
        let removed = AttachmentId::new(kr_ipc::new_uuid());
        let effects = Effects {
            steps: vec![
                Step::Write(Carried::plain(batch(b"before"))),
                Step::RemoveAttachment {
                    attachment: removed,
                    discarded: 0,
                },
                Step::Write(Carried::plain(batch(b"after"))),
                Step::Interrupt(kr_protocol::input::InterruptAction::NativeInterrupt),
            ],
            ..Effects::default()
        };

        let applied = input.apply_effects(effects);

        assert_eq!(
            taken(&mut input),
            vec![batch(b"before")],
            "only what the machine ordered before the session's step is queued here"
        );
        let order: Vec<&str> = applied
            .owed
            .iter()
            .map(|step| match step {
                Step::RemoveAttachment { .. } => "remove",
                Step::Write(_) => "write",
                Step::Interrupt(_) => "interrupt",
                _ => "other",
            })
            .collect();
        assert_eq!(
            order,
            ["remove", "write", "interrupt"],
            "the session carries out the rest in the machine's order"
        );
    }

    /// KR-REQ-08.48: the share of the queue the host's own answers may fill is what the answers
    /// themselves hold. The keystrokes a takeover made stale wait in the queue until the writer
    /// reaches them, and they are no answer's: they count against the whole budget, which they
    /// still hold, and not against the answers' share.
    #[test]
    fn the_keystrokes_a_takeover_left_behind_do_not_spend_the_answers_share() {
        let mut input = domain();
        input.queue_input(InputBatch::Lease {
            epoch: 0,
            bytes: vec![b'x'; MAX_PENDING_REPLY_BYTES],
            paste: PasteTransition::default(),
            authority_deadline_boot_ms: None,
            authority_utc_deadline_ms: None,
        });
        // The lease changes hands. Its own count goes with the takeover, and the bytes stay in the
        // queue until a writer reaches them and sees they are stale; no writer runs here.
        let ended = input.end_lease(0);
        assert_eq!(ended.left, MAX_PENDING_REPLY_BYTES as u64);

        let answer = b"\x1b[0n".to_vec();
        let _ = input.queue_replies(vec![crate::projection::LaneReply {
            cursor_report: false,
            bytes: answer.clone(),
            expires_at_ms: None,
        }]);

        let queued: Vec<InputBatch> = taken(&mut input)
            .into_iter()
            .filter(|batch| matches!(batch, InputBatch::Reply { .. }))
            .collect();
        assert_eq!(
            queued,
            vec![InputBatch::Reply {
                bytes: answer,
                expires_at_ms: None
            }],
            "the answer is queued, with the whole budget still far from spent"
        );

        // The share is still a share: it is what the answers have not spent, to the byte, and a
        // reply that fills it leaves none for the next.
        let room = MAX_PENDING_REPLY_BYTES - b"\x1b[0n".len();
        let reply = |len: usize| crate::projection::LaneReply {
            cursor_report: false,
            bytes: vec![b'r'; len],
            expires_at_ms: None,
        };
        assert_eq!(
            input.reply_allowance().bytes,
            room,
            "the lane may give up what the share has left"
        );
        let _ = input.queue_replies(vec![reply(room)]);
        assert_eq!(
            input.reply_allowance().bytes,
            0,
            "a reply that fills the share leaves none for another"
        );
    }

    /// The host's own answers are bounded by the whole room beside a person's keystrokes, in entries
    /// and in bytes, and they leave the place and the delimiter that the recogniser can still
    /// release, as the keystrokes do.
    #[test]
    fn the_answers_are_bounded_by_the_whole_room_beside_the_keystrokes() {
        let keys = |len: usize| InputBatch::Lease {
            epoch: 0,
            bytes: vec![b'x'; len],
            paste: PasteTransition::default(),
            authority_deadline_boot_ms: None,
            authority_utc_deadline_ms: None,
        };
        let reply = |len: usize| crate::projection::LaneReply {
            cursor_report: false,
            bytes: vec![b'r'; len],
            expires_at_ms: None,
        };
        let delimiter = PASTE_END.len();

        // Bytes: what is free is what a reply and one delimiter need, to the byte.
        let mut input = domain();
        input.queue_input(keys(MAX_QUEUED_INPUT_BYTES - delimiter - 4));
        // With the writer: what a batch owes the room travels with it, so the room stays charged
        // for as long as the batch is held.
        let with_the_writer = input.take_pending();
        assert_eq!(
            input.reply_allowance().bytes,
            4,
            "four bytes and a delimiter fit, and five do not"
        );

        // Entries: a reply and the place kept for a released prefix.
        let mut input = domain();
        for _ in 0..MAX_QUEUED_INPUT_FRAMES - 2 {
            input.queue_input(keys(1));
        }
        let still_with_the_writer = input.take_pending();
        assert_eq!(input.reply_allowance().replies, 1, "one more entry fits");
        let _ = input.queue_replies(vec![reply(1)]);
        assert_eq!(
            input.reply_allowance().replies,
            0,
            "the entry that is left is the one kept for the recogniser"
        );
        assert!(input.input_room().held().frames <= MAX_QUEUED_INPUT_FRAMES);
        drop((with_the_writer, still_with_the_writer));
    }

    /// KR-REQ-08.48: a reply bypasses the paste recogniser. Bytes of a reply that the recogniser
    /// would read as the start of a bracketed paste, or hold back as the first bytes of one, open no
    /// paste and are not held: the reply is queued whole, as the host's own, and the gate the next
    /// reply waits on stays open. No reply the broker builds carries such bytes today; one that
    /// echoed what the application sent would, and the application must not be able to open a paste
    /// in the person's framing through it. The session is a managed one whose root editor is
    /// reading, because that is the session in which a reply is accounted beside the person's keys.
    #[test]
    fn a_reply_that_reads_as_the_start_of_a_paste_opens_none_and_is_not_held() {
        for text in [&b"\x1b[200~inside"[..], b"\x1b[20", b"ok\x1b[200", b"\x1b"] {
            let session_id = SessionId::new(kr_ipc::new_uuid());
            let mut input = InputDomain::new(session_id);
            input.install_fence(a_driver_with_its_root_editor_reading(session_id));
            let _ = input.set_bracketed_paste(true);

            let _ = input.queue_replies(vec![crate::projection::LaneReply {
                cursor_report: false,
                bytes: text.to_vec(),
                expires_at_ms: None,
            }]);

            assert!(!input.paste_open(), "{text:?} opened a paste");
            assert!(
                input.lane_gate().allows_write(),
                "{text:?} is held in the recogniser as the start of a frame"
            );
            assert_eq!(
                taken(&mut input),
                vec![batch(text)],
                "{text:?} is queued whole and as the host's own"
            );
        }
    }

    /// A driver whose bridge has registered and whose hooks are live, with the root editor at a
    /// prompt, so that the machine takes the host's own bytes into account.
    fn a_driver_with_its_root_editor_reading(session_id: SessionId) -> FenceDriver {
        use kr_protocol::ids::RequestId;
        use kr_protocol::root::{
            CwdRevision, EditorBufferRevision, EditorKeymap, EditorState, PendingReaderInput,
            PromptGeneration, ReaderContext, ReaderRevision, RootEditorEnterParams,
        };
        use kr_shell_integration::contract::events::{BridgeEvent, HooksActivated};
        use kr_shell_integration::contract::qualification::ShellKind;

        let mut driver = FenceDriver::new(
            session_id,
            LeaseView::unheld(InputLeaseEpoch::new(0)),
            Arc::new(kr_transport::clock::ManualClock::new()),
        );
        assert!(driver.registered(ShellKind::Zsh, "zle-5.9"));
        let _ = driver.bridge_event(
            RequestId::new(1),
            &BridgeEvent::HooksActivated(HooksActivated {
                session_id,
                prompt_generation: PromptGeneration::new(1),
                modules: Vec::new(),
            }),
        );
        let _ = driver.bridge_event(
            RequestId::new(2),
            &BridgeEvent::EditorEnter(RootEditorEnterParams {
                session_id,
                root_process: kr_ipc::identity::current_process_start_identity()
                    .expect("this process"),
                prompt_generation: PromptGeneration::new(1),
                reader_revision: ReaderRevision::new(1),
                reader_context: ReaderContext::Primary,
                editor: EditorState {
                    buffer_empty: true,
                    buffer_revision: EditorBufferRevision::new(1),
                    keymap: EditorKeymap::Emacs,
                    pending: PendingReaderInput::NONE,
                },
                cwd_revision: CwdRevision::new(1),
            }),
        );
        driver
    }

    /// A paste whose bytes the recogniser took and whose offer the root editor's machine then
    /// refused, because the session is closing, leaves the recogniser closed: no paste stands open,
    /// no prefix is held, and the refusal says that the session is closed.
    #[test]
    fn a_paste_the_machine_refused_after_the_recogniser_took_it_leaves_the_recogniser_closed() {
        let session_id = SessionId::new(kr_ipc::new_uuid());
        let mut input = InputDomain::new(session_id);
        input.set_state(SessionState::Live);
        let mut driver = a_driver_with_its_root_editor_reading(session_id);
        let _ = driver.session_closing();
        input.install_fence(driver);
        let _ = input.set_bracketed_paste(true);
        let holder = AttachmentId::new(kr_ipc::new_uuid());
        let _ = input.acquire(holder, a_connection());
        let epoch = input.lease.epoch();
        let path = PastePath::new("/state/a.png").expect("a path that can be quoted");
        let refused = input.paste_path(
            holder,
            epoch,
            0,
            &path,
            InputAuthority {
                boot_ms: None,
                utc_ms: None,
            },
            Instant::now(),
        );
        assert!(
            matches!(refused, Err(WorkerError::SessionClosed)),
            "the machine's refusal was not the session's closing"
        );
        assert!(!input.paste_open(), "a paste stands open");
        assert_eq!(input.framer.held_len(), 0, "a prefix is held");
        assert!(taken(&mut input).is_empty(), "a batch was queued");
    }

    fn editor_busy(attachment_id: AttachmentId) -> Step {
        Step::EditorBusy(Box::new(kr_protocol::root::EditorBusyEvent {
            session_id: SessionId::new(kr_ipc::new_uuid()),
            attachment_id,
            input_epoch: InputLeaseEpoch::new(1),
            reason: kr_protocol::root::EditorBusyReason::QueuesNotDrained,
            released_input_bytes: kr_protocol::scalars::U64::new(0),
            state: kr_protocol::root::FenceState::Unfenced,
        }))
    }

    /// An `editor_busy` event only tells a subscriber what happened. The bytes the machine ordered
    /// after it are queued at once, because a keystroke that expires a hold has no session to wait
    /// for them with, and the keystroke after it must not pass them.
    #[test]
    fn an_editor_busy_event_does_not_hold_back_the_bytes_ordered_after_it() {
        let mut input = domain();
        let holder = AttachmentId::new(kr_ipc::new_uuid());
        let effects = Effects {
            steps: vec![
                Step::Write(Carried::plain(batch(b"released"))),
                editor_busy(holder),
                Step::Write(Carried::plain(batch(b"typed"))),
            ],
            ..Effects::default()
        };

        let applied = input.apply_effects(effects);

        assert_eq!(
            taken(&mut input),
            vec![batch(b"released"), batch(b"typed")],
            "every byte is queued in the machine's order"
        );
        assert!(
            matches!(applied.owed.as_slice(), [Step::EditorBusy(_)]),
            "the event is the only thing left for the session"
        );
    }

    /// An event a keystroke left for the session is told before the events the next stimulus the
    /// session applies produces, and a keystroke after that leaves its event behind them.
    #[test]
    fn events_are_told_in_the_order_the_machine_produced_them() {
        let (first, second, third) = (
            AttachmentId::new(kr_ipc::new_uuid()),
            AttachmentId::new(kr_ipc::new_uuid()),
            AttachmentId::new(kr_ipc::new_uuid()),
        );
        let mut input = domain();
        // A keystroke sweeps an exchange that timed out: its event waits for the session.
        let keystroke = input.apply_effects(Effects {
            steps: vec![editor_busy(first)],
            ..Effects::default()
        });
        input.owe(keystroke.owed);

        // The next stimulus the session applies produces an event of its own.
        let applied = input.apply_effects(Effects {
            steps: vec![editor_busy(second)],
            ..Effects::default()
        });
        let told = |steps: &[Step]| -> Vec<AttachmentId> {
            steps
                .iter()
                .map(|step| match step {
                    Step::EditorBusy(event) => event.attachment_id,
                    other => panic!("not an event: {other:?}"),
                })
                .collect()
        };
        assert_eq!(
            told(&applied.owed),
            [first, second],
            "the older event is told first"
        );
        assert!(!input.is_owed(), "and nothing is left to be told twice");

        // A keystroke after that leaves its event behind the ones already handed over.
        let keystroke = input.apply_effects(Effects {
            steps: vec![editor_busy(third)],
            ..Effects::default()
        });
        assert_eq!(told(&keystroke.owed), [third]);
    }

    /// A step that must wait for a session step still does when an event came before it.
    #[test]
    fn a_session_step_behind_an_event_still_holds_back_what_follows_it() {
        let mut input = domain();
        let removed = AttachmentId::new(kr_ipc::new_uuid());
        let effects = Effects {
            steps: vec![
                editor_busy(removed),
                Step::RemoveAttachment {
                    attachment: removed,
                    discarded: 0,
                },
                Step::Write(Carried::plain(batch(b"after"))),
            ],
            ..Effects::default()
        };

        let applied = input.apply_effects(effects);

        assert!(
            input.take_pending().is_empty(),
            "nothing runs ahead of the removal"
        );
        assert!(
            matches!(
                applied.owed.as_slice(),
                [
                    Step::EditorBusy(_),
                    Step::RemoveAttachment { .. },
                    Step::Write(_)
                ]
            ),
            "the event, the removal and the write are the session's, in the machine's order"
        );
    }

    /// An attachment whose removal is owed is not typed at from the moment the machine orders it,
    /// whoever takes the domain before the session carries the removal out.
    #[test]
    fn an_attachment_whose_removal_is_owed_holds_no_capability_in_the_meantime() {
        let mut input = domain();
        let removed = AttachmentId::new(kr_ipc::new_uuid());
        let mut granted = CanonicalSet::new();
        granted.insert(AttachmentCapability::Input);
        input.grant(removed, granted);
        assert!(input.capabilities(removed).is_some());

        let applied = input.apply_effects(Effects {
            steps: vec![Step::RemoveAttachment {
                attachment: removed,
                discarded: 0,
            }],
            ..Effects::default()
        });

        assert_eq!(applied.owed.len(), 1, "the removal itself is the session's");
        assert!(
            input.capabilities(removed).is_none(),
            "and a keystroke from it is refused before the session removes it"
        );
    }

    fn shared() -> Arc<InputShared> {
        InputShared::new(domain())
    }

    fn a_connection() -> ConnectionId {
        ConnectionId::new(kr_ipc::new_uuid())
    }

    /// A hold that changes the holder adds one to the view epoch and wakes the watch, and so does
    /// the release that follows it.
    #[test]
    fn a_hold_that_changes_the_holder_adds_one_to_the_view_epoch_and_wakes_the_watch() {
        let shared = shared();
        let mut views = shared.views();
        let attachment = AttachmentId::new(kr_ipc::new_uuid());
        shared.lock().acquire(attachment, a_connection());
        assert_eq!(shared.lock().view_epoch(), 1, "the lease was taken");
        assert!(
            views.has_changed().expect("the sender is alive"),
            "the watch was not woken by the lease"
        );
        views.mark_unchanged();
        let epoch = shared.lock().epoch();
        shared.lock().release(attachment, epoch);
        assert_eq!(shared.lock().view_epoch(), 2, "the lease was released");
        assert!(views.has_changed().expect("the sender is alive"));
    }

    /// A change of the lifecycle state is a change of the view.
    #[test]
    fn a_change_of_the_lifecycle_state_adds_one_to_the_view_epoch() {
        let shared = shared();
        shared.lock().set_state(SessionState::Closing);
        assert_eq!(shared.lock().view_epoch(), 1);
        shared.lock().set_state(SessionState::Closed);
        assert_eq!(shared.lock().view_epoch(), 2);
    }

    /// A hold that only reads, and a hold that takes the domain mutably and leaves what the view
    /// reads as it was, add nothing and wake nothing.
    #[test]
    fn a_hold_that_leaves_what_the_view_reads_as_it_was_adds_nothing_and_wakes_nothing() {
        let shared = shared();
        let mut views = shared.views();
        let _ = shared.lock().state();
        assert_eq!(
            shared.lock().view_epoch(),
            0,
            "a hold that only read added to the epoch"
        );
        shared
            .lock()
            .acquire(AttachmentId::new(kr_ipc::new_uuid()), a_connection());
        views.mark_unchanged();
        let state = shared.lock().state();
        let _ = shared.lock().holder();
        shared.lock().set_state(state);
        assert_eq!(shared.lock().view_epoch(), 1);
        assert!(
            !views.has_changed().expect("the sender is alive"),
            "the watch was woken by a hold that changed nothing"
        );
    }

    /// A hold that ends in a panic tells nobody, because what it left cannot be trusted.
    #[test]
    fn a_hold_that_ends_in_a_panic_adds_nothing_and_wakes_nothing() {
        let shared = shared();
        let views = shared.views();
        let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut input = shared.lock();
            input.acquire(AttachmentId::new(kr_ipc::new_uuid()), a_connection());
            panic!("a hold that ends in a panic");
        }));
        assert!(ended.is_err());
        let epoch = shared
            .domain
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .view_epoch();
        assert_eq!(epoch, 0, "a panicking hold added to the epoch");
        assert!(!views.has_changed().expect("the sender is alive"));
    }

    /// A read of the launch view that finds the domain held is counted, and goes on when the hold
    /// ends.
    #[test]
    fn a_read_of_the_launch_view_that_finds_the_domain_held_is_counted() {
        let shared = shared();
        let held = shared.lock();
        let reading = Arc::clone(&shared);
        let reader = std::thread::spawn(move || {
            let _ = reading.lock_for_view();
        });
        // The case's own bound for the count: the reader waits for the domain that the case holds,
        // and the case waits for the count that the reader makes, so a read that is not counted
        // leaves the two waiting for each other until this passes.
        const COUNT_BOUND: std::time::Duration = std::time::Duration::from_secs(10);
        let started = Instant::now();
        while shared.view_waits() == 0 {
            assert!(
                started.elapsed() < COUNT_BOUND,
                "a read that waited for the held domain and the case that held it waited for each \
                 other: the read was not counted within {COUNT_BOUND:?}"
            );
            std::thread::yield_now();
        }
        drop(held);
        reader.join().expect("the read went on");
        assert_eq!(shared.view_waits(), 1);
        let _ = shared.lock_for_view();
        assert_eq!(
            shared.view_waits(),
            1,
            "a read that did not wait was counted"
        );
    }

    /// The span of a hold ends where the lock is let go, and the notice that the view moved is sent
    /// after that: at the end of the span the domain is free, at the notice it is free, and the
    /// span ends first. The recorded span runs from the lock's being held to its being let go.
    #[test]
    fn the_span_of_a_hold_ends_when_the_lock_is_let_go_and_the_wake_follows() {
        use std::cell::RefCell;
        use std::rc::Rc;

        let shared = shared();
        let trace = crate::trace::LockTrace::shared();
        trace.arm();
        let turns = Rc::new(RefCell::new(Vec::new()));
        let seen = Rc::clone(&turns);
        let domain = Arc::clone(&shared);
        probe::set(Some(Box::new(move |turn| {
            seen.borrow_mut()
                .push((turn, domain.domain.try_lock().is_ok()));
        })));
        {
            let mut input =
                shared.lock_traced(trace.acquisition(crate::trace::Site::InputAcceptance));
            input.acquire(AttachmentId::new(kr_ipc::new_uuid()), a_connection());
        }
        probe::set(None);
        assert_eq!(
            *turns.borrow(),
            [("stamp", true), ("wake", true)],
            "the span ends with the domain free, and then the notice is sent with it free"
        );
        let recording = trace.recording();
        let [event] = recording.events.as_slice() else {
            panic!("one span was recorded: {recording:?}");
        };
        assert!(
            event.begun <= event.held && event.held <= event.released,
            "the span began to wait, held the domain and let go of it in that order: {event:?}"
        );
    }
}

#[cfg(test)]
mod lane_tests;

#[cfg(test)]
mod paste_tests;
