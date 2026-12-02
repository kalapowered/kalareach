//! The helper: the thread that takes blocking work off the runtime, and what it promises its
//! callers.
//!
//! Every case here runs in this process and starts no process, signals none and removes nothing.
//! A "child" is a stand-in value with a drop counter, and a call that can wait is a job that waits
//! at a gate until the case opens it. Each case begins with a job that answers, so that it cannot
//! pass when nothing runs.

use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::ThreadId;
use std::time::Duration;

use kr_worker::testing::{
    Ends, HELPER_ROOM, Helper, OwnedRuntime, Reading, Rooms, ThreadFault, Within,
};
use tokio::time::Instant;

/// How long a case waits for something that has to happen before it says it did not. It decides
/// nothing but how long a wrong product takes to be told so.
const BOUND: Duration = Duration::from_secs(5);

/// How long a job waits at a gate that is never opened, so that a failed case leaves no thread
/// there for good.
const GATE_LIFE: Duration = Duration::from_secs(30);

/// Waits until `condition` holds, and says by `what` that it did not within `bound`.
async fn until(mut condition: impl FnMut() -> bool, bound: Duration, what: &str) {
    let end = std::time::Instant::now() + bound;
    while !condition() {
        assert!(
            std::time::Instant::now() < end,
            "{what}: not so after {bound:?}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn locked<T>(state: &Mutex<T>) -> MutexGuard<'_, T> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A deadline far enough off that nothing but the case decides when a caller leaves.
fn far() -> Instant {
    Instant::now() + GATE_LIFE
}

/// A deadline that a caller reaches while its job is held.
fn brief() -> Instant {
    Instant::now() + Duration::from_millis(100)
}

/// Where a job waits for the case: a stand-in for a call that can wait.
#[derive(Default)]
struct Gate {
    state: Mutex<(bool, usize)>,
    changed: Condvar,
}

impl Gate {
    /// Called by a job, on the helper's thread: waits until the case opens the gate.
    fn wait(&self) {
        let mut state = locked(&self.state);
        state.1 += 1;
        self.changed.notify_all();
        let _ = self
            .changed
            .wait_timeout_while(state, GATE_LIFE, |state| !state.0)
            .unwrap_or_else(PoisonError::into_inner);
    }

    fn open(&self) {
        locked(&self.state).0 = true;
        self.changed.notify_all();
    }

    /// How many jobs have come to the gate.
    fn arrived(&self) -> usize {
        locked(&self.state).1
    }
}

/// What happened to a stand-in: it was ended, or it was dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Event {
    Ended,
    Dropped,
}

/// What happened to probes, in the order it happened, and the thread each happened on.
#[derive(Default)]
struct Drops(Mutex<Vec<(Event, ThreadId)>>);

impl Drops {
    fn note(&self, event: Event) {
        locked(&self.0).push((event, std::thread::current().id()));
    }

    /// How many probes were dropped.
    fn count(&self) -> usize {
        locked(&self.0)
            .iter()
            .filter(|(event, _)| *event == Event::Dropped)
            .count()
    }

    /// What happened, in order.
    fn events(&self) -> Vec<Event> {
        locked(&self.0).iter().map(|(event, _)| *event).collect()
    }

    /// Whether everything that happened so far was on a thread other than this one.
    fn none_here(&self) -> bool {
        let here = std::thread::current().id();
        locked(&self.0).iter().all(|(_, thread)| *thread != here)
    }

    /// Whether everything that happened so far was on one thread.
    fn on_one_thread(&self) -> bool {
        let held = locked(&self.0);
        held.windows(2).all(|pair| pair[0].1 == pair[1].1)
    }
}

/// A stand-in for a child or a descriptor: it says on which thread it was ended, if it was, and on
/// which it was dropped.
struct Probe(Arc<Drops>);

impl Drop for Probe {
    fn drop(&mut self) {
        self.0.note(Event::Dropped);
    }
}

impl Ends for Probe {
    fn end(&mut self) {
        self.0.note(Event::Ended);
    }
}

/// A payload whose drop waits at a gate: a close that waits.
struct Blocker {
    gate: Arc<Gate>,
}

impl Drop for Blocker {
    fn drop(&mut self) {
        self.gate.wait();
    }
}

/// A value whose drop fails, as a close that panics would. It fails only when no other panic is
/// under way, so that a failed case does not turn into an abort.
struct Fails;

impl Drop for Fails {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            panic!("a value whose drop fails");
        }
    }
}

/// What a failing destructor fails with when what it fails with fails again: a panic payload whose
/// own drop panics. The payload is dropped after the failure was caught, so no other panic is under
/// way then and its drop fails; it fails only when none is, so that a failed case does not turn
/// into an abort.
struct Payload;

impl Drop for Payload {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            panic!("a panic payload whose drop fails");
        }
    }
}

/// A value whose drop fails with a [`Payload`].
struct FailsWithPayload;

impl Drop for FailsWithPayload {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            std::panic::panic_any(Payload);
        }
    }
}

/// A value whose drop says that it has begun, and then fails with a [`Payload`].
struct SaysThenFailsWithPayload(Arc<AtomicBool>);

impl Drop for SaysThenFailsWithPayload {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
        if !std::thread::panicking() {
            std::panic::panic_any(Payload);
        }
    }
}

/// A job that fails with a [`Payload`] once the case opens its gate. The panic is here and not in
/// a case's body.
fn fails_with_a_payload_at_the_gate(gate: &Gate) -> u32 {
    gate.wait();
    std::panic::panic_any(Payload)
}

/// A waker that says whether it was woken.
#[derive(Default)]
struct Woken(AtomicBool);

impl Wake for Woken {
    fn wake(self: Arc<Self>) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// A helper that answers a job, as the first thing a case asks of it.
async fn assert_answers(helper: &Helper) {
    assert_eq!(
        helper.call(far(), |_| 7_u32).await,
        Reading::Known(7),
        "a good job answers"
    );
}

/// A helper whose state holds `marker`: the marker's count is back to one only once the helper's
/// thread has ended and every handle of the helper is gone, so a case sees the end of the thread
/// in the count.
fn marked_helper(rooms: &Rooms, marker: &Arc<()>) -> Helper {
    let held = Arc::clone(marker);
    Helper::with_disposal_seam(rooms, move |_| {
        let _ = &held;
    })
}

/// A job that fails once the case opens its gate. The panic is here and not in a case's body, so
/// that a case which names this job holds no panic of its own.
fn fails_at_the_gate(gate: &Gate) -> u32 {
    gate.wait();
    panic!("a job that fails");
}

/// A caller's future that a case has polled once by hand: the first poll queues its job, and
/// nothing polls the future again until the case does.
type Call<'a, T> = Pin<Box<dyn Future<Output = Reading<T>> + 'a>>;

/// Offers `job` and polls the call once, so that its job is queued behind what the thread holds
/// and its caller has not left.
fn offer<'a, T: Send + 'static>(
    helper: &'a Helper,
    deadline: Instant,
    job: impl FnOnce(Within) -> T + Send + 'static,
) -> Call<'a, T> {
    let mut call: Call<'a, T> = Box::pin(helper.call(deadline, job));
    let waker = Waker::from(Arc::new(Woken::default()));
    let polled = call.as_mut().poll(&mut Context::from_waker(&waker));
    assert!(
        polled.is_pending(),
        "a call that waits for its job answered at once"
    );
    call
}

/// Offers `job` as [`offer`] does, for a value that the thread ends before it drops it when no
/// caller takes it.
fn offer_ending<'a, T: Ends>(
    helper: &'a Helper,
    deadline: Instant,
    job: impl FnOnce(Within) -> T + Send + 'static,
) -> Call<'a, T> {
    let mut call: Call<'a, T> = Box::pin(
        helper
            .reserve()
            .expect("a room for the call")
            .call_ending(deadline, job),
    );
    let waker = Waker::from(Arc::new(Woken::default()));
    let polled = call.as_mut().poll(&mut Context::from_waker(&waker));
    assert!(
        polled.is_pending(),
        "a call that waits for its job answered at once"
    );
    call
}

/// KR-REQ-11.26: a job that starts after its caller's deadline does nothing, and a disposal that
/// is queued after a deadline still runs.
#[tokio::test]
async fn kr_req_11_26_a_job_that_starts_after_its_callers_deadline_does_nothing() {
    let rooms = Rooms::new(HELPER_ROOM);
    let helper = Arc::new(Helper::new(&rooms));
    assert_answers(&helper).await;

    // The first job holds the thread, and the second job's caller leaves while it waits behind it.
    let gate = Arc::new(Gate::default());
    let held = tokio::spawn({
        let helper = Arc::clone(&helper);
        let gate = Arc::clone(&gate);
        async move {
            helper
                .call(far(), move |_| {
                    gate.wait();
                    1_u32
                })
                .await
        }
    });
    until(
        || gate.arrived() == 1,
        BOUND,
        "the first job holds the thread",
    )
    .await;
    let effects = Arc::new(AtomicUsize::new(0));
    let second = Arc::clone(&effects);
    let answer = helper
        .call(brief(), move |_| {
            second.fetch_add(1, Ordering::SeqCst);
            2_u32
        })
        .await;
    assert_eq!(answer, Reading::Unknown, "the caller left at its deadline");
    gate.open();
    assert_eq!(held.await.expect("the first caller"), Reading::Known(1));
    until(
        || rooms.free() == HELPER_ROOM,
        BOUND,
        "the skipped job gave its room back",
    )
    .await;
    assert_eq!(
        effects.load(Ordering::SeqCst),
        0,
        "a job that started after its caller's deadline did something"
    );

    // A disposal has no deadline: it runs after every phase's.
    let drops = Arc::new(Drops::default());
    helper
        .reserve()
        .expect("a room for the disposal")
        .dispose(Box::new(Probe(Arc::clone(&drops))));
    until(|| drops.count() == 1, BOUND, "the disposal ran").await;
    assert!(drops.none_here(), "the disposal ran on the caller's thread");
}

/// KR-REQ-11.26: a job that the thread reaches after its deadline does nothing even when its caller
/// has not yet left. The caller is polled once and not again until the case ends, so its departure
/// is not what skips the job.
#[tokio::test]
async fn kr_req_11_26_a_job_reached_after_its_deadline_does_nothing_though_its_caller_waits() {
    let rooms = Rooms::new(HELPER_ROOM);
    let helper = Helper::new(&rooms);
    assert_answers(&helper).await;

    let gate = Arc::new(Gate::default());
    let at_gate = Arc::clone(&gate);
    let held = offer(&helper, far(), move |_| {
        at_gate.wait();
        1_u32
    });
    until(
        || gate.arrived() == 1,
        BOUND,
        "the first job holds the thread",
    )
    .await;

    // Two jobs wait behind it: one whose time passes while it waits, and a control with time to
    // spare, which shows that a job that is reached in time runs.
    let effects = Arc::new(AtomicUsize::new(0));
    let late_effects = Arc::clone(&effects);
    let time = brief();
    let late = offer(&helper, time, move |_| {
        late_effects.fetch_add(1, Ordering::SeqCst);
        2_u32
    });
    let control_effects = Arc::new(AtomicUsize::new(0));
    let control_ran = Arc::clone(&control_effects);
    let control = offer(&helper, far(), move |_| {
        control_ran.fetch_add(1, Ordering::SeqCst);
        3_u32
    });
    until(
        || Instant::now() >= time,
        BOUND,
        "the time of the second job has passed",
    )
    .await;
    gate.open();
    assert_eq!(held.await, Reading::Known(1), "the held job answers");
    assert_eq!(
        control.await,
        Reading::Known(3),
        "the job behind the late one answers"
    );
    assert_eq!(
        control_effects.load(Ordering::SeqCst),
        1,
        "a job that was reached in time did not run"
    );
    assert_eq!(
        effects.load(Ordering::SeqCst),
        0,
        "a job that was reached after its time did something"
    );
    drop(late);
}

/// KR-REQ-11.26: a value that its job makes after the caller's deadline, while the caller has not
/// yet left, is ended and dropped by the thread and never published, and the caller is told that
/// nothing is known.
///
/// Red until the thread ends a value it does not publish.
#[tokio::test]
async fn kr_req_11_26_a_value_made_after_its_deadline_is_dropped_not_published() {
    let rooms = Rooms::new(HELPER_ROOM);
    let helper = Helper::new(&rooms);
    assert_answers(&helper).await;

    let drops = Arc::new(Drops::default());
    let gate = Arc::new(Gate::default());
    let at_gate = Arc::clone(&gate);
    let value = Arc::clone(&drops);
    let time = brief();
    let mut late = offer_ending(&helper, time, move |_| {
        at_gate.wait();
        Probe(value)
    });
    until(|| gate.arrived() == 1, BOUND, "the job is held").await;
    // A call behind it answers only once the first job's value has been settled.
    let behind = offer(&helper, far(), |_| 3_u32);
    until(
        || Instant::now() >= time,
        BOUND,
        "the time of the held job has passed",
    )
    .await;
    gate.open();
    assert_eq!(
        behind.await,
        Reading::Known(3),
        "the job behind the held one answers"
    );
    assert_eq!(
        drops.count(),
        1,
        "a value made after its caller's time was kept for the caller"
    );
    assert_eq!(
        drops.events(),
        [Event::Ended, Event::Dropped],
        "a value made after its deadline: the value was not ended once and then dropped"
    );
    assert!(
        drops.none_here() && drops.on_one_thread(),
        "a value made after its deadline: the value was not ended and dropped by the helper's thread"
    );
    assert_eq!(rooms.free(), HELPER_ROOM, "a value made late kept its room");

    let waker = Waker::from(Arc::new(Woken::default()));
    let told = late.as_mut().poll(&mut Context::from_waker(&waker));
    assert!(
        matches!(told, Poll::Ready(Reading::Unknown)),
        "the caller of a value made late was not told that nothing is known"
    );
}

/// KR-REQ-11.26: a job that takes its lock at the edge of its deadline reads the clock again and
/// inserts nothing.
#[tokio::test]
async fn kr_req_11_26_a_job_that_takes_its_lock_at_the_deadlines_edge_inserts_nothing() {
    let rooms = Rooms::new(HELPER_ROOM);
    let helper = Helper::new(&rooms);
    let inserted = Arc::new(AtomicUsize::new(0));

    // A lock taken in time lets the job insert.
    let in_time = Arc::clone(&inserted);
    let answer = helper
        .call(far(), move |within| {
            if within.locked(|_left| Some(())).is_some() {
                in_time.fetch_add(1, Ordering::SeqCst);
            }
        })
        .await;
    assert_eq!(answer, Reading::Known(()), "a good job answers");
    assert_eq!(inserted.load(Ordering::SeqCst), 1, "a lock taken in time");

    // A lock that is taken only after the deadline has passed lets it insert nothing.
    let gate = Arc::new(Gate::default());
    let deadline = Instant::now() + Duration::from_millis(300);
    let late = Arc::clone(&inserted);
    let at_lock = Arc::clone(&gate);
    let answer = helper
        .call(deadline, move |within| {
            let held = within.locked(|_left| {
                at_lock.wait();
                Some(())
            });
            if held.is_some() {
                late.fetch_add(1, Ordering::SeqCst);
            }
        })
        .await;
    assert_eq!(answer, Reading::Unknown, "the caller left at its deadline");
    until(|| gate.arrived() == 1, BOUND, "the job is at its lock").await;
    until(
        || Instant::now() >= deadline,
        BOUND,
        "the deadline has passed",
    )
    .await;
    gate.open();
    until(|| rooms.free() == HELPER_ROOM, BOUND, "the job has ended").await;
    assert_eq!(
        inserted.load(Ordering::SeqCst),
        1,
        "a lock taken after the deadline let the job insert"
    );
}

/// KR-REQ-11.26: a call offered behind a job whose caller has left answers at once and queues
/// nothing; work accepted after that job has ended runs after it; a call behind a note waits for
/// the note and answers.
#[tokio::test]
async fn kr_req_11_26_a_call_behind_a_job_whose_caller_left_answers_at_once_and_queues_nothing() {
    let rooms = Rooms::new(HELPER_ROOM);
    let helper = Arc::new(Helper::new(&rooms));
    assert_answers(&helper).await;

    // The first job's caller leaves while it is held.
    let gate = Arc::new(Gate::default());
    let order = Arc::new(Mutex::new(Vec::new()));
    let first = Arc::clone(&gate);
    let first_order = Arc::clone(&order);
    let answer = helper
        .call(brief(), move |_| {
            first.wait();
            locked(&first_order).push("first");
        })
        .await;
    assert_eq!(answer, Reading::Unknown, "the first caller left");
    until(|| gate.arrived() == 1, BOUND, "the first job is held").await;

    // Behind it, a call answers at once and its job is never queued: its first poll, with the first
    // job still held, is the answer. No wait stands between the call and the assertion.
    let ran = Arc::new(AtomicUsize::new(0));
    let behind = Arc::clone(&ran);
    let mut call = Box::pin(helper.call(far(), move |_| {
        behind.fetch_add(1, Ordering::SeqCst);
    }));
    let waker = Waker::from(Arc::new(Woken::default()));
    let polled = call.as_mut().poll(&mut Context::from_waker(&waker));
    assert!(
        matches!(polled, Poll::Ready(Reading::Unknown)),
        "the call behind a job whose caller left did not answer at once"
    );
    gate.open();
    until(
        || rooms.free() == HELPER_ROOM,
        BOUND,
        "the first job has ended",
    )
    .await;
    assert_eq!(ran.load(Ordering::SeqCst), 0, "the refused job was queued");
    // A room goes back before the thread has cleared its job as the one it runs, and a call made
    // in between is refused: a note, run after the job, shows that the thread has gone on.
    barrier(&helper).await.open();

    // Work accepted once the first job has ended runs after it.
    let after = Arc::clone(&order);
    let answer = helper
        .call(far(), move |_| locked(&after).push("after"))
        .await;
    assert_eq!(answer, Reading::Known(()));
    assert_eq!(
        *locked(&order),
        ["first", "after"],
        "work accepted later ran before an earlier job ended"
    );

    // A call behind a note is not refused: it waits for the note, within its own deadline.
    let note_gate = Arc::new(Gate::default());
    let at_note = Arc::clone(&note_gate);
    helper.note(move || at_note.wait());
    until(|| note_gate.arrived() == 1, BOUND, "the note is held").await;
    let waiting = tokio::spawn({
        let helper = Arc::clone(&helper);
        async move { helper.call(far(), |_| 5_u32).await }
    });
    until(
        || rooms.free() == HELPER_ROOM - 2,
        BOUND,
        "the call is queued behind the note",
    )
    .await;
    note_gate.open();
    assert_eq!(
        waiting.await.expect("the waiting caller"),
        Reading::Known(5),
        "a call behind a note answers"
    );
}

/// KR-REQ-11.26: a value that arrives after its caller has left, or whose caller was cancelled or
/// dropped before it took the value, is ended and then dropped once, by the helper's thread, and
/// never by the caller.
///
/// Red until the thread ends a value that no caller takes, on each of the three paths.
#[tokio::test]
async fn kr_req_11_26_a_late_value_is_dropped_once_by_the_helpers_thread() {
    let rooms = Rooms::new(HELPER_ROOM);
    let helper = Arc::new(Helper::new(&rooms));
    assert_answers(&helper).await;

    // The caller left at its deadline, and the job's value arrives later.
    let drops = Arc::new(Drops::default());
    let gate = Arc::new(Gate::default());
    let at_gate = Arc::clone(&gate);
    let value = Arc::clone(&drops);
    let answer = helper
        .reserve()
        .expect("a room for the call")
        .call_ending(brief(), move |_| {
            at_gate.wait();
            Probe(value)
        })
        .await;
    assert!(matches!(answer, Reading::Unknown), "the caller left");
    gate.open();
    until(|| drops.count() == 1, BOUND, "the late value was dropped").await;
    assert_eq!(
        drops.events(),
        [Event::Ended, Event::Dropped],
        "a value that arrived after its caller left: the value was not ended once and then dropped"
    );
    assert!(
        drops.none_here() && drops.on_one_thread(),
        "a value that arrived after its caller left: the value was not ended and dropped by the helper's thread"
    );
    until(|| rooms.free() == HELPER_ROOM, BOUND, "the room went back").await;
    // The room goes back before the thread has cleared the job it ran, and a call made in between
    // is refused: a note, run after that job, shows that the thread has gone on.
    barrier(&helper).await.open();

    // The caller was cancelled before the value was published.
    let drops = Arc::new(Drops::default());
    let gate = Arc::new(Gate::default());
    let at_gate = Arc::clone(&gate);
    let value = Arc::clone(&drops);
    let cancelled = tokio::spawn({
        let helper = Arc::clone(&helper);
        async move {
            helper
                .reserve()
                .expect("a room for the call")
                .call_ending(far(), move |_| {
                    at_gate.wait();
                    Probe(value)
                })
                .await
        }
    });
    until(|| gate.arrived() == 1, BOUND, "the job is held").await;
    cancelled.abort();
    assert!(cancelled.await.is_err(), "the caller was cancelled");
    gate.open();
    until(|| drops.count() == 1, BOUND, "the value was dropped").await;
    assert_eq!(
        drops.events(),
        [Event::Ended, Event::Dropped],
        "a value whose caller was cancelled: the value was not ended once and then dropped"
    );
    assert!(
        drops.none_here() && drops.on_one_thread(),
        "a value whose caller was cancelled: the value was not ended and dropped by the helper's thread"
    );
    until(|| rooms.free() == HELPER_ROOM, BOUND, "the room went back").await;
    // As above: the call that follows is offered after the thread has cleared the job.
    barrier(&helper).await.open();

    // The caller's future was dropped after the value was published and before it was taken.
    let drops = Arc::new(Drops::default());
    let gate = Arc::new(Gate::default());
    let at_gate = Arc::clone(&gate);
    let value = Arc::clone(&drops);
    let woken = Arc::new(Woken::default());
    let waker = Waker::from(Arc::clone(&woken));
    let mut context = Context::from_waker(&waker);
    let mut call = Box::pin(helper.reserve().expect("a room for the call").call_ending(
        far(),
        move |_| {
            at_gate.wait();
            Probe(value)
        },
    ));
    assert!(matches!(call.as_mut().poll(&mut context), Poll::Pending));
    until(|| gate.arrived() == 1, BOUND, "the job is held").await;
    gate.open();
    until(
        || woken.0.load(Ordering::SeqCst),
        BOUND,
        "the value was published",
    )
    .await;
    drop(call);
    until(|| drops.count() == 1, BOUND, "the value was dropped").await;
    assert_eq!(
        drops.events(),
        [Event::Ended, Event::Dropped],
        "a value whose caller was dropped after the publication: the value was not ended once and then dropped"
    );
    assert!(
        drops.none_here() && drops.on_one_thread(),
        "a value whose caller was dropped after the publication: the value was not ended and dropped by the helper's thread"
    );
    until(|| rooms.free() == HELPER_ROOM, BOUND, "the room went back").await;
}

/// KR-REQ-11.26: a disposal whose close waits does not hold its caller, keeps its room, and makes
/// the next call answer that it does not know at once.
#[tokio::test]
async fn kr_req_11_26_a_disposal_that_waits_keeps_its_room_and_refuses_the_next_call() {
    let rooms = Rooms::new(HELPER_ROOM);
    let helper = Helper::new(&rooms);
    assert_answers(&helper).await;

    let gate = Arc::new(Gate::default());
    helper
        .reserve()
        .expect("a room for the disposal")
        .dispose(Box::new(Blocker {
            gate: Arc::clone(&gate),
        }));
    until(
        || gate.arrived() == 1,
        BOUND,
        "the close is waiting on the helper's thread",
    )
    .await;
    assert_eq!(
        rooms.free(),
        HELPER_ROOM - 1,
        "a disposal that waits gave its room back"
    );

    // The call's first poll, with the close still waiting, is its answer. No wait stands between
    // the call and the assertion.
    let ran = Arc::new(AtomicUsize::new(0));
    let behind = Arc::clone(&ran);
    let mut call = Box::pin(helper.call(far(), move |_| {
        behind.fetch_add(1, Ordering::SeqCst);
    }));
    let waker = Waker::from(Arc::new(Woken::default()));
    let polled = call.as_mut().poll(&mut Context::from_waker(&waker));
    assert!(
        matches!(polled, Poll::Ready(Reading::Unknown)),
        "the call behind a disposal did not answer at once while the close was waiting"
    );
    assert_eq!(ran.load(Ordering::SeqCst), 0, "the refused job was queued");

    gate.open();
    until(
        || rooms.free() == HELPER_ROOM,
        BOUND,
        "the disposal ended and gave its room back",
    )
    .await;
    // A room goes back before the thread has cleared the disposal as the job it runs, and a call
    // made in between is refused: a note, run after the disposal, shows that the thread has gone
    // on.
    barrier(&helper).await.open();
    assert_answers(&helper).await;
}

/// KR-REQ-11.26: once the helper's thread has run a disposal to its end and waits for work again,
/// it no longer holds the disposal as the job it runs, so a call offered then is answered and not
/// refused.
///
/// A reservation that stays unused keeps the thread waiting after the disposal instead of ending.
/// The case counts the thread's waits while the disposal is held, so that the wait it sees next is
/// the thread's own, after it has cleared the job.
#[tokio::test]
async fn kr_req_11_26_a_call_is_answered_once_the_thread_has_cleared_a_disposal_and_waits_again() {
    let watch = ThreadFault::watching();
    let rooms = Rooms::new(HELPER_ROOM);
    let helper = Helper::with_thread_fault(&rooms, Arc::clone(&watch));
    let kept = helper.reserve().expect("a room for the call");
    until(
        || watch.parks() >= 1,
        BOUND,
        "the thread waits for the reservation to be used",
    )
    .await;

    let gate = Arc::new(Gate::default());
    helper
        .reserve()
        .expect("a room for the disposal")
        .dispose(Box::new(Blocker {
            gate: Arc::clone(&gate),
        }));
    until(
        || gate.arrived() == 1,
        BOUND,
        "the close is waiting on the helper's thread",
    )
    .await;
    // The thread is inside the disposal and does not wait: each wait counted after this read comes
    // after the thread has run the disposal and cleared it.
    let waited = watch.parks();
    gate.open();
    until(
        || watch.parks() > waited,
        BOUND,
        "the thread waits for work again after the disposal",
    )
    .await;

    assert_eq!(
        kept.call(far(), |_| 7_u32).await,
        Reading::Known(7),
        "a call offered after the disposal had ended was refused: the thread still held the disposal"
    );
}

/// KR-REQ-11.26: when the helper's thread ends by failing inside a disposal, the disposal is not
/// left as the job it runs, so a call offered afterwards is answered and not refused.
///
/// The disposal's value fails with a payload whose own drop fails, which no catch of the thread
/// stops: the thread ends by unwinding. The case reserves rooms until a new thread waits for work,
/// which only a reservation made after the old thread ended can start.
#[tokio::test]
async fn kr_req_11_26_a_call_is_answered_after_the_thread_ended_inside_a_disposal() {
    let rooms = Rooms::new(HELPER_ROOM + 32);
    let watch = ThreadFault::watching();
    let helper = Helper::with_thread_fault(&rooms, Arc::clone(&watch));
    assert_answers(&helper).await;

    let begun = Arc::new(AtomicBool::new(false));
    helper
        .reserve()
        .expect("a room for the disposal")
        .dispose(Box::new(SaysThenFailsWithPayload(Arc::clone(&begun))));
    until(
        || begun.load(Ordering::SeqCst),
        BOUND,
        "the disposal began on the helper's thread",
    )
    .await;
    // The thread does not wait again: whatever it counted before is the count to pass.
    let waited = watch.parks();
    let mut reservations = Vec::new();
    until(
        || {
            reservations.push(helper.reserve().expect("a room for a reservation"));
            watch.parks() > waited
        },
        BOUND,
        "a new thread waits for work after the old one ended",
    )
    .await;

    let kept = reservations.pop().expect("a reservation was made");
    assert_eq!(
        kept.call(far(), |_| 7_u32).await,
        Reading::Known(7),
        "a call offered after the thread ended inside a disposal was refused: the disposal stayed as the job it runs"
    );
}

/// KR-REQ-11.26: a value that its caller left unread is closed on the helper's thread, and the room
/// it holds goes back once that close has ended, not when the caller leaves.
#[tokio::test]
async fn kr_req_11_26_a_value_left_unread_keeps_its_room_until_its_close_has_ended() {
    let rooms = Rooms::new(HELPER_ROOM);
    let helper = Helper::new(&rooms);
    assert_answers(&helper).await;

    // The job's value is a close that waits at a gate of its own. The caller polls once, so it is
    // told when the value is published, and leaves without taking it.
    let job_gate = Arc::new(Gate::default());
    let close_gate = Arc::new(Gate::default());
    let at_job = Arc::clone(&job_gate);
    let at_close = Arc::clone(&close_gate);
    let woken = Arc::new(Woken::default());
    let waker = Waker::from(Arc::clone(&woken));
    let mut call = Box::pin(helper.call(far(), move |_| {
        at_job.wait();
        Blocker { gate: at_close }
    }));
    assert!(matches!(
        call.as_mut().poll(&mut Context::from_waker(&waker)),
        Poll::Pending
    ));
    until(|| job_gate.arrived() == 1, BOUND, "the job is held").await;
    job_gate.open();
    until(
        || woken.0.load(Ordering::SeqCst),
        BOUND,
        "the value was published",
    )
    .await;
    drop(call);
    until(
        || close_gate.arrived() == 1,
        BOUND,
        "the value's close is waiting on the helper's thread",
    )
    .await;
    assert_eq!(
        rooms.free(),
        HELPER_ROOM - 1,
        "a room went back before the value's close had ended"
    );
    close_gate.open();
    until(
        || rooms.free() == HELPER_ROOM,
        BOUND,
        "the close ended and the room went back",
    )
    .await;
    // A room goes back before the thread has cleared the disposal as the job it runs, and a call
    // made in between is refused: a note, run after the disposal, shows that the thread has gone
    // on.
    barrier(&helper).await.open();
    assert_answers(&helper).await;
}

/// KR-REQ-11.26: jobs run one at a time and in the order they were offered: with one job held and
/// two more queued behind it (the worker's three rooms), the held job ends first and the others
/// follow, oldest first.
#[tokio::test]
async fn kr_req_11_26_jobs_run_in_the_order_they_were_offered() {
    let rooms = Rooms::new(HELPER_ROOM);
    let helper = Helper::new(&rooms);
    assert_answers(&helper).await;

    // Each job answers with its own place in the order the thread ran the jobs.
    let places = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new(Gate::default());
    let at_gate = Arc::clone(&gate);
    let held_place = Arc::clone(&places);
    let held = offer(&helper, far(), move |_| {
        at_gate.wait();
        held_place.fetch_add(1, Ordering::SeqCst)
    });
    until(
        || gate.arrived() == 1,
        BOUND,
        "the first job holds the thread",
    )
    .await;

    // Each call is polled once, in turn, so each job is queued before the next is offered.
    let first_place = Arc::clone(&places);
    let first = offer(&helper, far(), move |_| {
        first_place.fetch_add(1, Ordering::SeqCst)
    });
    let second_place = Arc::clone(&places);
    let second = offer(&helper, far(), move |_| {
        second_place.fetch_add(1, Ordering::SeqCst)
    });
    gate.open();
    assert_eq!(held.await, Reading::Known(0), "the held job ran first");
    assert_eq!(
        first.await,
        Reading::Known(1),
        "the job offered first did not run next"
    );
    assert_eq!(
        second.await,
        Reading::Known(2),
        "the job offered second did not run last"
    );
}

/// KR-REQ-11.26: the rooms are the worker's, not a helper's: one more call than there are rooms,
/// across helpers, is refused at once with nothing made, abandoned jobs keep their rooms until
/// they end, and notes beyond the rooms all land.
#[tokio::test]
async fn kr_req_11_26_the_rooms_are_the_workers_and_a_full_helper_refuses_at_once() {
    let rooms = Rooms::new(HELPER_ROOM);
    let helpers: Vec<Arc<Helper>> = (0..=HELPER_ROOM)
        .map(|_| Arc::new(Helper::new(&rooms)))
        .collect();
    assert_answers(&helpers[HELPER_ROOM]).await;

    // Every room is held by a job whose caller has left.
    let gate = Arc::new(Gate::default());
    for helper in &helpers[..HELPER_ROOM] {
        let at_gate = Arc::clone(&gate);
        let answer = helper.call(brief(), move |_| at_gate.wait()).await;
        assert_eq!(answer, Reading::Unknown, "the caller left");
    }
    until(
        || gate.arrived() == HELPER_ROOM,
        BOUND,
        "every room is held by a job",
    )
    .await;
    assert_eq!(rooms.free(), 0, "an abandoned job gave its room back");

    // One more is refused at once, before anything it would hand over is made.
    let made = Arc::new(AtomicUsize::new(0));
    let last = &helpers[HELPER_ROOM];
    assert!(
        last.reserve().is_err(),
        "a room was found where none is free"
    );
    let input = Arc::clone(&made);
    let answer = tokio::time::timeout(
        BOUND,
        last.call(far(), move |_| {
            input.fetch_add(1, Ordering::SeqCst);
        }),
    )
    .await
    .expect("the call answered at once");
    assert_eq!(answer, Reading::Unknown);
    assert_eq!(
        made.load(Ordering::SeqCst),
        0,
        "a refused call made something"
    );
    assert_eq!(rooms.free(), 0, "a refused call took or gave a room");

    gate.open();
    until(
        || rooms.free() == HELPER_ROOM,
        BOUND,
        "the abandoned jobs ended and gave their rooms back",
    )
    .await;
    // A room goes back before the thread has cleared its job as the one it runs, and a call made
    // in between is refused: a note, run after the jobs, shows that the thread has gone on.
    barrier(&helpers[0]).await.open();

    // Notes offered at once, more than there are rooms, all land: they share one pending list.
    let held = Arc::new(Gate::default());
    let at_held = Arc::clone(&held);
    let holder = tokio::spawn({
        let helper = Arc::clone(&helpers[0]);
        async move { helper.call(far(), move |_| at_held.wait()).await }
    });
    until(
        || held.arrived() == 1,
        BOUND,
        "a job holds the thread while the notes are offered",
    )
    .await;
    let landed = Arc::new(AtomicUsize::new(0));
    for _ in 0..HELPER_ROOM + 2 {
        let landed = Arc::clone(&landed);
        helpers[0].note(move || {
            landed.fetch_add(1, Ordering::SeqCst);
        });
    }
    held.open();
    assert_eq!(holder.await.expect("the holder"), Reading::Known(()));
    until(
        || landed.load(Ordering::SeqCst) == HELPER_ROOM + 2,
        BOUND,
        "every note landed",
    )
    .await;
}

/// KR-REQ-11.26: a helper whose thread cannot start refuses before anything is made; a job that
/// panics answers that it does not know, and the job behind it runs with no new offer; a disposal
/// queued when the thread fails is never dropped on the caller's thread.
#[tokio::test]
async fn kr_req_11_26_a_failed_thread_or_job_leaves_no_value_on_the_callers_thread() {
    let rooms = Rooms::new(HELPER_ROOM);
    assert_answers(&Helper::new(&rooms)).await;

    // A thread that cannot start refuses the reservation, and no room is kept.
    let refusing = Helper::with_failing_start(&rooms);
    assert!(refusing.reserve().is_err(), "a thread that cannot start");
    assert_eq!(rooms.free(), HELPER_ROOM, "a refusal kept a room");

    // A job that panics answers that it does not know, and the job behind it runs.
    let helper = Arc::new(Helper::new(&rooms));
    let gate = Arc::new(Gate::default());
    let at_gate = Arc::clone(&gate);
    let failing = tokio::spawn({
        let helper = Arc::clone(&helper);
        async move {
            helper
                .call(far(), move |_| fails_at_the_gate(&at_gate))
                .await
        }
    });
    until(|| gate.arrived() == 1, BOUND, "the failing job is held").await;
    let behind = tokio::spawn({
        let helper = Arc::clone(&helper);
        async move { helper.call(far(), |_| 9_u32).await }
    });
    until(
        || rooms.free() == HELPER_ROOM - 2,
        BOUND,
        "the second job is queued behind it",
    )
    .await;
    gate.open();
    assert_eq!(
        failing.await.expect("the failing caller"),
        Reading::<u32>::Unknown,
        "a job that panicked answered"
    );
    assert_eq!(
        behind.await.expect("the second caller"),
        Reading::Known(9),
        "the job behind a panic did not run"
    );

    // A disposal queued when the thread fails is forgotten with the helper, not dropped here.
    let drops = Arc::new(Drops::default());
    let fault = ThreadFault::armed();
    let failing = Helper::with_thread_fault(&rooms, Arc::clone(&fault));
    let reservation = failing.reserve().expect("the thread starts");
    until(|| fault.fired(), BOUND, "the thread failed").await;
    reservation.dispose(Box::new(Probe(Arc::clone(&drops))));
    drop(failing);
    // The failed thread still holds the helper's state until it has unwound: the fault's count
    // is back to one only after the state has dropped, and what the state does with its queue
    // is done by then.
    until(
        || Arc::strong_count(&fault) == 1,
        BOUND,
        "the failed thread let go of the helper's state",
    )
    .await;
    assert_eq!(drops.count(), 0, "a queued disposal was dropped");
    assert_eq!(
        rooms.free(),
        HELPER_ROOM - 1,
        "the room of a descriptor that is still open went back"
    );
}

/// KR-REQ-11.26: a job that panics is caught where it runs, so its caller is told that nothing is
/// known as soon as the job has ended, not at the caller's own deadline, and the job's room goes
/// back with it. The caller is polled once and not again until the job behind it has answered.
#[tokio::test]
async fn kr_req_11_26_a_job_that_panics_tells_its_caller_and_frees_its_room_when_it_ends() {
    let rooms = Rooms::new(HELPER_ROOM);
    let helper = Helper::new(&rooms);
    assert_answers(&helper).await;

    let gate = Arc::new(Gate::default());
    let at_gate = Arc::clone(&gate);
    let mut failing = offer(&helper, far(), move |_| fails_at_the_gate(&at_gate));
    until(
        || gate.arrived() == 1,
        BOUND,
        "the failing job holds the thread",
    )
    .await;
    let behind = offer(&helper, far(), |_| 9_u32);
    gate.open();
    // The thread runs the job behind only once the failing job has ended.
    assert_eq!(
        behind.await,
        Reading::Known(9),
        "the job behind a panic did not run"
    );
    let waker = Waker::from(Arc::new(Woken::default()));
    let told = failing.as_mut().poll(&mut Context::from_waker(&waker));
    assert!(
        matches!(told, Poll::Ready(Reading::Unknown)),
        "the caller of a job that panicked was not told that nothing is known"
    );
    assert_eq!(
        rooms.free(),
        HELPER_ROOM,
        "a job that panicked kept its room"
    );
}

/// KR-REQ-11.26: a fixture's runtime ends in bounded time, though a blocking task of its own
/// never ends: its drop gives up on the task and returns while the task is still held.
///
/// The drop gives the task `RUNTIME_END`, five seconds, and that is how long this case takes when
/// the fixture is right. The task waits at its gate for thirty seconds if nothing opens it, so a
/// fixture that waits for the task returns after the task has ended, and the case sees that in the
/// task's own mark, not in a measure of time.
#[tokio::test]
async fn kr_req_11_26_a_fixtures_runtime_ends_in_bounded_time() {
    let runtime = OwnedRuntime::new();
    let gate = Arc::new(Gate::default());
    let at_gate = Arc::clone(&gate);
    let task_ended = Arc::new(AtomicBool::new(false));
    let marked = Arc::clone(&task_ended);
    runtime.spawn_blocking(move || {
        at_gate.wait();
        marked.store(true, Ordering::SeqCst);
    });
    until(
        || gate.arrived() == 1,
        BOUND,
        "the blocking task holds a thread of the runtime",
    )
    .await;
    // A runtime is not dropped inside a task of another: the drop runs on a thread of its own, and
    // the case waits for that thread.
    std::thread::spawn(move || drop(runtime))
        .join()
        .expect("the thread that drops the runtime");
    assert!(
        !task_ended.load(Ordering::SeqCst),
        "the fixture's runtime waited for a blocking task that was still held"
    );
    gate.open();
}

/// Holds the helper's thread at a gate with a call that its caller has polled once.
async fn held_thread(helper: &Helper) -> (Arc<Gate>, Call<'_, ()>) {
    let gate = Arc::new(Gate::default());
    let at_gate = Arc::clone(&gate);
    let held = offer(helper, far(), move |_| at_gate.wait());
    until(|| gate.arrived() == 1, BOUND, "the first job is held").await;
    (gate, held)
}

/// Queues a note behind every job that is queued and waits until the thread has come to it. The
/// thread runs jobs in order, so each job queued before has ended, and has settled its call, when
/// the note is at its gate. A note holds one room and refuses no call. The note waits until the
/// returned gate is opened.
async fn barrier(helper: &Helper) -> Arc<Gate> {
    let gate = Arc::new(Gate::default());
    let at_gate = Arc::clone(&gate);
    helper.note(move || at_gate.wait());
    until(
        || gate.arrived() == 1,
        BOUND,
        "the thread has come to the note behind the queued jobs",
    )
    .await;
    gate
}

/// KR-REQ-11.26: a call that a reservation refuses behind a disposal gives its job to the
/// helper's thread with its room, and its caller never drops what the job owns.
///
/// The reservation comes first and the input after it, as a caller with something to protect does:
/// the room is there, and the refusal comes from the disposal that the thread has not finished.
#[tokio::test]
async fn kr_req_11_26_a_call_refused_behind_a_disposal_gives_its_job_to_the_thread() {
    let rooms = Rooms::new(HELPER_ROOM);
    let helper = Helper::new(&rooms);
    assert_answers(&helper).await;

    let gate = Arc::new(Gate::default());
    helper
        .reserve()
        .expect("a room for the disposal")
        .dispose(Box::new(Blocker {
            gate: Arc::clone(&gate),
        }));
    until(
        || gate.arrived() == 1,
        BOUND,
        "the close is waiting on the helper's thread",
    )
    .await;

    let reservation = helper.reserve().expect("a room for the call");
    let drops = Arc::new(Drops::default());
    let input = Probe(Arc::clone(&drops));
    let mut call = Box::pin(reservation.call(far(), move |_| {
        drop(input);
        5_u32
    }));
    let waker = Waker::from(Arc::new(Woken::default()));
    let polled = call.as_mut().poll(&mut Context::from_waker(&waker));
    assert!(
        matches!(polled, Poll::Ready(Reading::Unknown)),
        "the call behind a disposal did not answer at once"
    );
    assert_eq!(
        drops.count(),
        0,
        "the caller dropped the input of a job that was refused"
    );

    gate.open();
    until(
        || drops.count() == 1,
        BOUND,
        "the helper's thread dropped the refused job's input",
    )
    .await;
    assert!(
        drops.none_here(),
        "the refused job's input was dropped on the caller's thread"
    );
    until(
        || rooms.free() == HELPER_ROOM,
        BOUND,
        "the refused call's room went back after its job was dropped",
    )
    .await;
    // A room goes back before the thread has cleared the disposal as the job it runs, and a call
    // made in between is refused: a note, run after the disposal, shows that the thread has gone
    // on.
    barrier(&helper).await.open();
    assert_answers(&helper).await;
}

/// KR-REQ-11.26: a call offered while the helper's thread drops the input of a job that was
/// refused answers at once and queues nothing, as one behind any disposal does: the refused job is
/// a disposal, and the drop of its input can wait.
#[tokio::test]
async fn kr_req_11_26_a_call_behind_a_refused_jobs_disposal_answers_at_once() {
    let rooms = Rooms::new(HELPER_ROOM);
    let helper = Helper::new(&rooms);
    assert_answers(&helper).await;

    let first = Arc::new(Gate::default());
    helper
        .reserve()
        .expect("a room for the first disposal")
        .dispose(Box::new(Blocker {
            gate: Arc::clone(&first),
        }));
    until(
        || first.arrived() == 1,
        BOUND,
        "the first close is waiting on the helper's thread",
    )
    .await;

    let second = Arc::new(Gate::default());
    let reservation = helper.reserve().expect("a room for the refused call");
    let input = Blocker {
        gate: Arc::clone(&second),
    };
    let mut refused = Box::pin(reservation.call(far(), move |_| {
        drop(input);
        5_u32
    }));
    let waker = Waker::from(Arc::new(Woken::default()));
    let polled = refused.as_mut().poll(&mut Context::from_waker(&waker));
    assert!(
        matches!(polled, Poll::Ready(Reading::Unknown)),
        "the call behind a disposal did not answer at once"
    );

    first.open();
    until(
        || second.arrived() == 1,
        BOUND,
        "the thread is dropping the refused job's input",
    )
    .await;
    let ran = Arc::new(AtomicUsize::new(0));
    let marked = Arc::clone(&ran);
    let mut next = Box::pin(helper.call(far(), move |_| {
        marked.fetch_add(1, Ordering::SeqCst);
    }));
    let polled = next.as_mut().poll(&mut Context::from_waker(&waker));
    assert!(
        matches!(polled, Poll::Ready(Reading::Unknown)),
        "a call behind the disposal of a refused job's input did not answer at once: {polled:?}"
    );
    assert_eq!(ran.load(Ordering::SeqCst), 0, "the refused call's job ran");

    second.open();
    until(
        || rooms.free() == HELPER_ROOM,
        BOUND,
        "the refused job's input was dropped and the rooms went back",
    )
    .await;
    barrier(&helper).await.open();
    assert_answers(&helper).await;
    assert_eq!(
        ran.load(Ordering::SeqCst),
        0,
        "the job of a call that was refused ran"
    );
}

/// KR-REQ-11.26: a call made from a reservation and dropped before its first poll leaves its job to
/// the helper's thread: the job is queued when the call is made, not when it is first polled.
#[tokio::test]
async fn kr_req_11_26_a_reservations_call_dropped_before_its_first_poll_leaves_its_job_to_the_thread()
 {
    let rooms = Rooms::new(HELPER_ROOM);
    let helper = Helper::new(&rooms);
    assert_answers(&helper).await;
    let (gate, held) = held_thread(&helper).await;

    let drops = Arc::new(Drops::default());
    let input = Probe(Arc::clone(&drops));
    let call = helper
        .reserve()
        .expect("a room for the call")
        .call(far(), move |_| drop(input));
    drop(call);
    assert_eq!(
        drops.count(),
        0,
        "a call dropped before its first poll dropped its job on the caller's thread"
    );

    gate.open();
    assert_eq!(held.await, Reading::Known(()), "the held job answers");
    until(
        || drops.count() == 1,
        BOUND,
        "the helper's thread dropped the job of the call that was dropped",
    )
    .await;
    assert!(
        drops.none_here(),
        "the job of a call dropped before its first poll was dropped on the caller's thread"
    );
    until(
        || rooms.free() == HELPER_ROOM,
        BOUND,
        "the room of the dropped call went back",
    )
    .await;
}

/// KR-REQ-11.26: the same for a call made on the helper: it reserves and queues its job when it is
/// made, so a call dropped before its first poll leaves the job to the thread.
#[tokio::test]
async fn kr_req_11_26_a_helpers_call_dropped_before_its_first_poll_leaves_its_job_to_the_thread() {
    let rooms = Rooms::new(HELPER_ROOM);
    let helper = Helper::new(&rooms);
    assert_answers(&helper).await;
    let (gate, held) = held_thread(&helper).await;

    let drops = Arc::new(Drops::default());
    let input = Probe(Arc::clone(&drops));
    let call = helper.call(far(), move |_| drop(input));
    drop(call);
    assert_eq!(
        drops.count(),
        0,
        "a call dropped before its first poll dropped its job on the caller's thread"
    );

    gate.open();
    assert_eq!(held.await, Reading::Known(()), "the held job answers");
    until(
        || drops.count() == 1,
        BOUND,
        "the helper's thread dropped the job of the call that was dropped",
    )
    .await;
    assert!(
        drops.none_here(),
        "the job of a call dropped before its first poll was dropped on the caller's thread"
    );
    until(
        || rooms.free() == HELPER_ROOM,
        BOUND,
        "the room of the dropped call went back",
    )
    .await;
}

/// KR-REQ-11.26: a job that is skipped because its deadline passed while it waited is dropped on
/// the helper's thread, and an input whose drop fails does not leave the call unsettled: the
/// call's room is back in the count before anything else runs, though its caller still holds the
/// future, and the helper's thread ends once nothing is left to do.
///
/// The caller's future is kept and not polled again, so that the slot it holds cannot give the
/// room back: only the thread's own settlement does. A note behind the job shows that the thread
/// has gone on.
#[tokio::test]
async fn kr_req_11_26_a_skipped_jobs_input_that_fails_to_drop_leaves_no_call_unsettled() {
    let rooms = Rooms::new(HELPER_ROOM);
    let marker = Arc::new(());
    let helper = marked_helper(&rooms, &marker);
    assert_answers(&helper).await;
    let (gate, held) = held_thread(&helper).await;

    let input = Fails;
    let time = brief();
    let skipped = offer(&helper, time, move |_| {
        drop(input);
        1_u8
    });
    until(
        || Instant::now() >= time,
        BOUND,
        "the time of the second job has passed",
    )
    .await;
    gate.open();
    assert_eq!(held.await, Reading::Known(()), "the held job answers");
    let behind = barrier(&helper).await;
    assert_eq!(
        rooms.free(),
        HELPER_ROOM - 1,
        "the skipped call's room did not go back, though its caller still holds the future"
    );
    assert_eq!(
        skipped.await,
        Reading::Unknown,
        "a job that was skipped for its deadline answered"
    );
    behind.open();
    until(
        || rooms.free() == HELPER_ROOM,
        BOUND,
        "the skipped call's room went back",
    )
    .await;
    drop(helper);
    until(
        || Arc::strong_count(&marker) == 1,
        BOUND,
        "the helper's thread ended after a skipped job's input failed to drop",
    )
    .await;
}

/// KR-REQ-11.26: a value made after its caller's deadline is dropped on the helper's thread, and a
/// value whose drop fails does not leave the call unsettled: the call's room is back in the count
/// before anything else runs, though its caller still holds the future, and the helper's thread
/// ends once nothing is left to do.
///
/// The caller's future is kept and not polled again, so that the slot it holds cannot give the
/// room back: only the thread's own settlement does. A note behind the job shows that the thread
/// has gone on.
#[tokio::test]
async fn kr_req_11_26_a_late_value_that_fails_to_drop_leaves_no_call_unsettled() {
    let rooms = Rooms::new(HELPER_ROOM);
    let marker = Arc::new(());
    let helper = marked_helper(&rooms, &marker);
    assert_answers(&helper).await;

    let gate = Arc::new(Gate::default());
    let at_gate = Arc::clone(&gate);
    let time = brief();
    let late = offer(&helper, time, move |_| {
        at_gate.wait();
        Fails
    });
    until(|| gate.arrived() == 1, BOUND, "the job is held").await;
    until(
        || Instant::now() >= time,
        BOUND,
        "the time of the held job has passed",
    )
    .await;
    gate.open();
    let behind = barrier(&helper).await;
    assert_eq!(
        rooms.free(),
        HELPER_ROOM - 1,
        "the late call's room did not go back, though its caller still holds the future"
    );
    let answer = late.await;
    assert!(
        matches!(answer, Reading::Unknown),
        "a value made after its caller's time was given to the caller"
    );
    behind.open();
    until(
        || rooms.free() == HELPER_ROOM,
        BOUND,
        "the late call's room went back",
    )
    .await;
    drop(helper);
    until(
        || Arc::strong_count(&marker) == 1,
        BOUND,
        "the helper's thread ended after a late value failed to drop",
    )
    .await;
}

/// KR-REQ-11.26: a skipped job's input whose drop fails with a panic payload that fails to drop
/// does not leave the call unsettled: the call's room is back in the count before anything else
/// runs, though its caller still holds the future.
#[tokio::test]
async fn kr_req_11_26_a_skipped_jobs_input_that_fails_with_a_failing_payload_leaves_no_call_unsettled()
 {
    let rooms = Rooms::new(HELPER_ROOM);
    let helper = Helper::new(&rooms);
    assert_answers(&helper).await;
    let (gate, held) = held_thread(&helper).await;

    let input = FailsWithPayload;
    let time = brief();
    let skipped = offer(&helper, time, move |_| {
        drop(input);
        1_u8
    });
    until(
        || Instant::now() >= time,
        BOUND,
        "the time of the second job has passed",
    )
    .await;
    gate.open();
    assert_eq!(held.await, Reading::Known(()), "the held job answers");
    let behind = barrier(&helper).await;
    assert_eq!(
        rooms.free(),
        HELPER_ROOM - 1,
        "the skipped call's room did not go back, though its caller still holds the future"
    );
    assert_eq!(
        skipped.await,
        Reading::Unknown,
        "a job that was skipped for its deadline answered"
    );
    behind.open();
    until(
        || rooms.free() == HELPER_ROOM,
        BOUND,
        "the skipped call's room went back",
    )
    .await;
}

/// KR-REQ-11.26: a late value whose drop fails with a panic payload that fails to drop does not
/// leave the call unsettled: the call's room is back in the count before anything else runs,
/// though its caller still holds the future.
#[tokio::test]
async fn kr_req_11_26_a_late_value_that_fails_with_a_failing_payload_leaves_no_call_unsettled() {
    let rooms = Rooms::new(HELPER_ROOM);
    let helper = Helper::new(&rooms);
    assert_answers(&helper).await;

    let gate = Arc::new(Gate::default());
    let at_gate = Arc::clone(&gate);
    let time = brief();
    let late = offer(&helper, time, move |_| {
        at_gate.wait();
        FailsWithPayload
    });
    until(|| gate.arrived() == 1, BOUND, "the job is held").await;
    until(
        || Instant::now() >= time,
        BOUND,
        "the time of the held job has passed",
    )
    .await;
    gate.open();
    let behind = barrier(&helper).await;
    assert_eq!(
        rooms.free(),
        HELPER_ROOM - 1,
        "the late call's room did not go back, though its caller still holds the future"
    );
    let answer = late.await;
    assert!(
        matches!(answer, Reading::Unknown),
        "a value made after its caller's time was given to the caller"
    );
    behind.open();
    until(
        || rooms.free() == HELPER_ROOM,
        BOUND,
        "the late call's room went back",
    )
    .await;
}

/// KR-REQ-11.26: a job that fails with a panic payload that fails to drop does not leave the call
/// unsettled: the call's room is back in the count before anything else runs, though its caller
/// still holds the future.
#[tokio::test]
async fn kr_req_11_26_a_job_that_fails_with_a_failing_payload_leaves_no_call_unsettled() {
    let rooms = Rooms::new(HELPER_ROOM);
    let helper = Helper::new(&rooms);
    assert_answers(&helper).await;

    let gate = Arc::new(Gate::default());
    let at_gate = Arc::clone(&gate);
    let failing = offer(&helper, far(), move |_| {
        fails_with_a_payload_at_the_gate(&at_gate)
    });
    until(|| gate.arrived() == 1, BOUND, "the job is held").await;
    gate.open();
    let behind = barrier(&helper).await;
    assert_eq!(
        rooms.free(),
        HELPER_ROOM - 1,
        "the failed call's room did not go back, though its caller still holds the future"
    );
    assert_eq!(
        failing.await,
        Reading::Unknown,
        "a job that failed answered"
    );
    behind.open();
    until(
        || rooms.free() == HELPER_ROOM,
        BOUND,
        "the failed call's room went back",
    )
    .await;
}

/// KR-REQ-11.26: while the thread still drops a value made after its caller's deadline, a call
/// offered next answers at once and queues nothing, though its predecessor's caller was told that
/// nothing is known only after the slot was closed.
#[tokio::test]
async fn kr_req_11_26_a_call_behind_a_late_value_that_is_still_dropping_answers_at_once() {
    let rooms = Rooms::new(HELPER_ROOM);
    let helper = Helper::new(&rooms);
    assert_answers(&helper).await;

    let gate = Arc::new(Gate::default());
    let at_gate = Arc::clone(&gate);
    let drop_gate = Arc::new(Gate::default());
    let value = Arc::clone(&drop_gate);
    let time = brief();
    let late = offer(&helper, time, move |_| {
        at_gate.wait();
        Blocker { gate: value }
    });
    until(|| gate.arrived() == 1, BOUND, "the job is held").await;
    until(
        || Instant::now() >= time,
        BOUND,
        "the time of the held job has passed",
    )
    .await;
    gate.open();
    until(
        || drop_gate.arrived() == 1,
        BOUND,
        "the thread is dropping the late value",
    )
    .await;
    // The caller is polled only now: the slot is closed and the value is still being dropped.
    let answer = late.await;
    assert!(
        matches!(answer, Reading::Unknown),
        "a value made after its caller's time was given to the caller"
    );

    let ran = Arc::new(AtomicUsize::new(0));
    let behind = Arc::clone(&ran);
    let mut next = Box::pin(helper.call(far(), move |_| {
        behind.fetch_add(1, Ordering::SeqCst);
    }));
    let waker = Waker::from(Arc::new(Woken::default()));
    let polled = next.as_mut().poll(&mut Context::from_waker(&waker));
    assert!(
        matches!(polled, Poll::Ready(Reading::Unknown)),
        "a call behind a late value that was still being dropped did not answer at once"
    );
    assert_eq!(ran.load(Ordering::SeqCst), 0, "the refused job was queued");

    drop_gate.open();
    until(
        || rooms.free() == HELPER_ROOM,
        BOUND,
        "the late value was dropped and the rooms went back",
    )
    .await;
    // A room goes back before the thread has cleared the job as the one it runs, and a call made
    // in between is refused: a note, run after the job, shows that the thread has gone on.
    barrier(&helper).await.open();
    assert_answers(&helper).await;
}

/// KR-REQ-11.26: while the thread drops the input of a job it skipped because its deadline had
/// passed, a call offered next answers at once and queues nothing, though the skipped job's caller
/// has not yet been told that nothing is known.
#[tokio::test]
async fn kr_req_11_26_a_call_behind_a_skipped_job_whose_input_is_still_dropping_answers_at_once() {
    let rooms = Rooms::new(HELPER_ROOM);
    let helper = Helper::new(&rooms);
    assert_answers(&helper).await;
    let (gate, held) = held_thread(&helper).await;

    let drop_gate = Arc::new(Gate::default());
    let input = Blocker {
        gate: Arc::clone(&drop_gate),
    };
    let time = brief();
    let skipped = offer(&helper, time, move |_| {
        drop(input);
        1_u8
    });
    until(
        || Instant::now() >= time,
        BOUND,
        "the time of the second job has passed",
    )
    .await;
    gate.open();
    assert_eq!(held.await, Reading::Known(()), "the held job answers");
    until(
        || drop_gate.arrived() == 1,
        BOUND,
        "the thread is dropping the skipped job's input",
    )
    .await;

    // The skipped job's caller is polled only after the call below: it has not yet left.
    let ran = Arc::new(AtomicUsize::new(0));
    let behind = Arc::clone(&ran);
    let mut next = Box::pin(helper.call(far(), move |_| {
        behind.fetch_add(1, Ordering::SeqCst);
    }));
    let waker = Waker::from(Arc::new(Woken::default()));
    let polled = next.as_mut().poll(&mut Context::from_waker(&waker));
    assert!(
        matches!(polled, Poll::Ready(Reading::Unknown)),
        "a call behind a skipped job that was still being dropped did not answer at once"
    );
    assert_eq!(ran.load(Ordering::SeqCst), 0, "the refused job was queued");
    assert_eq!(
        skipped.await,
        Reading::Unknown,
        "a job that was skipped for its deadline answered"
    );

    drop_gate.open();
    until(
        || rooms.free() == HELPER_ROOM,
        BOUND,
        "the skipped job's input was dropped and the rooms went back",
    )
    .await;
    // A room goes back before the thread has cleared the job as the one it runs, and a call made
    // in between is refused: a note, run after the job, shows that the thread has gone on.
    barrier(&helper).await.open();
    assert_answers(&helper).await;
}

/// A note that fails. The panic is here and not in a case's body.
fn a_note_that_fails() {
    panic!("a note that fails");
}

/// Makes a helper with a watch on its thread, lets `act` use it, and waits until the helper's
/// thread has ended and nothing holds the helper's state, or has waited for work again: the watch's
/// count is one again once the thread has ended. `act` answers how often the thread had waited
/// just before the last thing it did that lets the thread end, and gives the helper up. Answers the
/// watch, for the case to assert on: a thread that waits again instead of ending shows at once, and
/// a thread that does nothing shows only at the bound.
async fn thread_ends_after<Act, Done>(what: &str, act: Act) -> Arc<ThreadFault>
where
    Act: FnOnce(Helper, Arc<ThreadFault>) -> Done,
    Done: Future<Output = usize>,
{
    let watch = ThreadFault::watching();
    let helper = Helper::with_thread_fault(&Rooms::new(HELPER_ROOM), Arc::clone(&watch));
    let waited = act(helper, Arc::clone(&watch)).await;
    until(
        || Arc::strong_count(&watch) == 1 || watch.parks() > waited,
        BOUND,
        what,
    )
    .await;
    watch
}

/// KR-REQ-11.26: the helper's thread ends once a waited call's result has been taken and the helper
/// is gone.
///
/// The result is taken only once the thread has begun to wait for it: the take is what wakes the
/// thread, so a take that comes first would end the thread without that wake. The watch counts
/// each wait under the state's lock, and the take needs that lock.
#[tokio::test]
async fn kr_req_11_26_the_thread_ends_after_a_waited_calls_result_is_taken() {
    let watch = ThreadFault::watching();
    let helper = Helper::with_thread_fault(&Rooms::new(HELPER_ROOM), Arc::clone(&watch));
    assert_answers(&helper).await;
    // The call is not polled before the thread waits: its job is queued when it is made. The job is
    // held at a gate, and the count is read while it is held: the thread cannot wait while it runs
    // the job, and every wait for the reservation that the call took first is counted by then, so
    // the next wait is the one for the result.
    let gate = Arc::new(Gate::default());
    let at_gate = Arc::clone(&gate);
    let call = helper.call(far(), move |_| {
        at_gate.wait();
        3_u32
    });
    until(|| gate.arrived() == 1, BOUND, "the job is held").await;
    let waits = watch.parks();
    gate.open();
    until(
        || watch.parks() > waits,
        BOUND,
        "the thread waits for the call's result to be taken",
    )
    .await;
    let waited = watch.parks();
    assert_eq!(call.await, Reading::Known(3), "the call answers");
    drop(helper);
    // The thread ends, or it waits again: a thread that still counts the call as one it waits for
    // does the second, and that shows at once and not only at the bound.
    until(
        || Arc::strong_count(&watch) == 1 || watch.parks() > waited,
        BOUND,
        "the thread neither ended nor waited again after a call's result was taken",
    )
    .await;
    assert_eq!(
        Arc::strong_count(&watch),
        1,
        "the thread waited again after a call's result was taken"
    );
}

/// KR-REQ-11.26: the helper's thread ends once a reservation that was not used has been dropped and
/// the helper is gone.
#[tokio::test]
async fn kr_req_11_26_the_thread_ends_after_an_unused_reservation_is_dropped() {
    let watch = thread_ends_after(
        "the thread neither ended nor waited again after a reservation was dropped",
        |helper, watch| async move {
            let reservation = helper.reserve().expect("a room");
            until(
                || watch.parks() >= 1,
                BOUND,
                "the thread waits for the reservation to be used",
            )
            .await;
            let waited = watch.parks();
            drop(reservation);
            waited
        },
    )
    .await;
    assert_eq!(
        Arc::strong_count(&watch),
        1,
        "the thread waited again after a reservation was dropped"
    );
}

/// KR-REQ-11.26: the helper's thread ends once a disposal has run and the helper is gone.
#[tokio::test]
async fn kr_req_11_26_the_thread_ends_after_a_disposal_has_run() {
    let watch = thread_ends_after(
        "the thread neither ended nor waited again after a disposal",
        |helper, watch| async move {
            let reservation = helper.reserve().expect("a room");
            until(
                || watch.parks() >= 1,
                BOUND,
                "the thread waits for the reservation to be used",
            )
            .await;
            let waited = watch.parks();
            let drops = Arc::new(Drops::default());
            reservation.dispose(Box::new(Probe(Arc::clone(&drops))));
            until(|| drops.count() == 1, BOUND, "the payload was dropped").await;
            waited
        },
    )
    .await;
    assert_eq!(
        Arc::strong_count(&watch),
        1,
        "the thread waited again after a disposal"
    );
}

/// KR-REQ-11.26: the helper's thread ends once a call whose caller left before its job ended has
/// been settled and the helper is gone.
#[tokio::test]
async fn kr_req_11_26_the_thread_ends_after_a_call_its_caller_left_is_settled() {
    let watch = thread_ends_after(
        "the thread neither ended nor waited again after a call was cancelled",
        |helper, watch| async move {
            let (gate, held) = held_thread(&helper).await;
            drop(held);
            let waited = watch.parks();
            gate.open();
            waited
        },
    )
    .await;
    assert_eq!(
        Arc::strong_count(&watch),
        1,
        "the thread waited again after a call was cancelled"
    );
}

/// KR-REQ-11.26: a job whose caller dropped its future before the deadline does nothing, though it
/// was queued, and a job offered next is refused at once.
///
/// A disposal is queued behind the cancelled job, and the case reads the job's mark only after that
/// disposal has run: the thread runs jobs in order.
#[tokio::test]
async fn kr_req_11_26_a_job_whose_caller_dropped_its_future_does_nothing() {
    let rooms = Rooms::new(HELPER_ROOM);
    let helper = Helper::new(&rooms);
    assert_answers(&helper).await;
    let (gate, held) = held_thread(&helper).await;

    let ran = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&ran);
    let cancelled = offer(&helper, far(), move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
    });
    drop(cancelled);
    let drops = Arc::new(Drops::default());
    helper
        .reserve()
        .expect("a room for the disposal")
        .dispose(Box::new(Probe(Arc::clone(&drops))));
    gate.open();
    assert_eq!(held.await, Reading::Known(()), "the held job answers");
    until(
        || drops.count() == 1,
        BOUND,
        "the disposal behind the cancelled job ran",
    )
    .await;
    assert_eq!(
        ran.load(Ordering::SeqCst),
        0,
        "a job whose caller had left before the deadline ran"
    );
}

/// KR-REQ-11.26: a call offered while the job ahead of it runs for a caller that dropped its
/// future answers at once, and queues nothing.
#[tokio::test]
async fn kr_req_11_26_a_call_behind_a_job_whose_caller_dropped_its_future_answers_at_once() {
    let rooms = Rooms::new(HELPER_ROOM);
    let helper = Helper::new(&rooms);
    assert_answers(&helper).await;
    let (gate, held) = held_thread(&helper).await;
    drop(held);

    let ran = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&ran);
    let mut next = Box::pin(helper.call(far(), move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
    }));
    let waker = Waker::from(Arc::new(Woken::default()));
    let polled = next.as_mut().poll(&mut Context::from_waker(&waker));
    assert!(
        matches!(polled, Poll::Ready(Reading::Unknown)),
        "a call behind a job whose caller had dropped its future did not answer at once"
    );
    gate.open();
    until(
        || rooms.free() == HELPER_ROOM,
        BOUND,
        "the jobs ended and the rooms went back",
    )
    .await;
    assert_eq!(ran.load(Ordering::SeqCst), 0, "the refused job was run");
}

/// KR-REQ-11.26: a call offered behind a disposal that is queued and has not started answers at
/// once, as one behind a disposal that runs does.
#[tokio::test]
async fn kr_req_11_26_a_call_behind_a_queued_disposal_answers_at_once() {
    let rooms = Rooms::new(HELPER_ROOM);
    let helper = Helper::new(&rooms);
    assert_answers(&helper).await;
    let (gate, held) = held_thread(&helper).await;
    let drops = Arc::new(Drops::default());
    helper
        .reserve()
        .expect("a room for the disposal")
        .dispose(Box::new(Probe(Arc::clone(&drops))));

    let mut next = Box::pin(helper.call(far(), |_| 1_u8));
    let waker = Waker::from(Arc::new(Woken::default()));
    let polled = next.as_mut().poll(&mut Context::from_waker(&waker));
    assert!(
        matches!(polled, Poll::Ready(Reading::Unknown)),
        "a call behind a disposal that had not started did not answer at once"
    );
    gate.open();
    assert_eq!(held.await, Reading::Known(()), "the held job answers");
    until(|| drops.count() == 1, BOUND, "the queued disposal ran").await;
}

/// KR-REQ-11.26: a note offered after an earlier batch of notes has run is run too.
///
/// A call is made behind each note, and the note's mark is read when the call has answered: the
/// thread runs jobs in order, and a call waits behind a note.
#[tokio::test]
async fn kr_req_11_26_a_note_offered_after_a_batch_has_run_is_run() {
    let rooms = Rooms::new(HELPER_ROOM);
    let helper = Helper::new(&rooms);
    assert_answers(&helper).await;
    let ran = Arc::new(AtomicUsize::new(0));
    for round in 1..=2 {
        let counted = Arc::clone(&ran);
        helper.note(move || {
            counted.fetch_add(1, Ordering::SeqCst);
        });
        assert_eq!(
            helper.call(far(), |_| ()).await,
            Reading::Known(()),
            "the call behind the note answers"
        );
        assert_eq!(
            ran.load(Ordering::SeqCst),
            round,
            "the note of round {round} was not run"
        );
    }
}

/// KR-REQ-11.26: a note that fails does not end its batch: the notes after it run.
#[tokio::test]
async fn kr_req_11_26_a_note_that_fails_does_not_end_its_batch() {
    let rooms = Rooms::new(HELPER_ROOM);
    let helper = Helper::new(&rooms);
    assert_answers(&helper).await;
    let (gate, held) = held_thread(&helper).await;
    let ran = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&ran);
    helper.note(a_note_that_fails);
    helper.note(move || {
        counted.fetch_add(1, Ordering::SeqCst);
    });
    gate.open();
    assert_eq!(held.await, Reading::Known(()), "the held job answers");
    assert_eq!(
        helper.call(far(), |_| ()).await,
        Reading::Known(()),
        "the call behind the notes answers"
    );
    assert_eq!(
        ran.load(Ordering::SeqCst),
        1,
        "a note after a failed one was not run"
    );
}

/// KR-REQ-11.26: a disposal that fails does not end the helper's thread: the job queued behind it
/// runs on the same thread, which is the thread that began the disposal.
#[tokio::test]
async fn kr_req_11_26_a_disposal_that_fails_does_not_end_the_thread() {
    let rooms = Rooms::new(HELPER_ROOM);
    let gate = Arc::new(Gate::default());
    let seen = Arc::new(Mutex::new(Vec::<ThreadId>::new()));
    let at_gate = Arc::clone(&gate);
    let disposing = Arc::clone(&seen);
    let helper = Helper::with_disposal_seam(&rooms, move |_| {
        locked(&disposing).push(std::thread::current().id());
        at_gate.wait();
    });
    assert_answers(&helper).await;
    helper
        .reserve()
        .expect("a room for the disposal")
        .dispose(Box::new(Fails));
    until(|| gate.arrived() == 1, BOUND, "the disposal is held").await;
    let noting = Arc::clone(&seen);
    helper.note(move || locked(&noting).push(std::thread::current().id()));
    gate.open();
    until(
        || rooms.free() >= HELPER_ROOM - 1,
        BOUND,
        "the failed disposal gave its room back",
    )
    .await;
    // The room goes back while the disposal fails, before the thread has cleared the disposal as
    // the job it runs, and a call made in between is refused. A reservation makes sure that a
    // thread runs, as it would for any caller, and the note's mark shows that the thread has gone
    // on: the call is made after it.
    let reservation = helper.reserve().expect("a room for the call");
    until(
        || locked(&seen).len() == 2,
        BOUND,
        "the note behind the failed disposal ran",
    )
    .await;
    assert_eq!(
        reservation.call(far(), |_| ()).await,
        Reading::Known(()),
        "the call after the note answers"
    );
    let seen = locked(&seen);
    assert_eq!(
        seen.len(),
        2,
        "the disposal and the note were not both seen"
    );
    assert_eq!(
        seen[0], seen[1],
        "the job behind a failed disposal ran on another thread"
    );
}

/// KR-REQ-11.26: a job reads the time left to its deadline, and takes a lock with it: more than
/// nothing, and no more than the deadline allowed when the job was queued.
#[tokio::test]
async fn kr_req_11_26_a_job_reads_the_time_left_to_its_deadline() {
    let helper = Helper::new(&Rooms::new(HELPER_ROOM));
    assert_answers(&helper).await;
    let read = helper
        .call(far(), |within| {
            let left = within.left();
            let mut offered = Duration::ZERO;
            let taken = within.locked(|time| {
                offered = time;
                Some(())
            });
            (left, offered, taken.is_some())
        })
        .await;
    assert!(matches!(read, Reading::Known(_)), "the job did not answer");
    if let Reading::Known((left, offered, taken)) = read {
        assert!(taken, "a lock taken in time was given up");
        for (what, time) in [("read", left), ("offered to a lock", offered)] {
            assert!(
                time > Duration::ZERO && time <= GATE_LIFE,
                "the time left, {what}, was {time:?}"
            );
        }
    }
}
