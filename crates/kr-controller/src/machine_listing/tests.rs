//! The keeper's cases: what follows each answer, the gap between tries, what a sign-out's refusal
//! leaves, and the one request that leaves the computer.
//!
//! The service, the sign-in and the clock are stand-ins the cases give. Every wait of a case has a
//! bound of its own, so a keeper that never gets where a case expects fails the case and does not
//! hang it.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::AtomicUsize;

use kr_client::retry::UserAction;
use kr_client::services::machines::{ListingId, MachineList};
use kr_client::services::{AccountToken, ServiceHeader, ServiceHttpAnswer};
use kr_client::shown::Shown;
use kr_protocol::error::ProtocolError;
use kr_protocol::hostinfo::DoctorStatus;
use rusqlite::Connection;

use super::*;
use crate::testing::HeldTimer;

const ACCOUNT: &str = "account-1";

/// A refusal with the codes the keeper tells apart.
fn refused(code: ErrorCode, service_code: Option<&'static str>) -> ClientError {
    ClientError::Refused {
        error: ProtocolError::new(code, "the stand-in refused"),
        retry_after_seconds: None,
        action: UserAction::Nothing,
        service_code,
        alternatives: Default::default(),
    }
}

/// A request that was cut: its write may or may not stand.
fn cut() -> ClientError {
    ClientError::refusal(
        ErrorCode::OutcomeUnknown,
        Shown::said("the stand-in cut the request"),
    )
}

/// What the wait of a case is held to.
const BOUND: Duration = Duration::from_secs(20);

async fn within<T>(what: &str, wait: impl Future<Output = T>) -> T {
    tokio::time::timeout(BOUND, wait)
        .await
        .unwrap_or_else(|_| panic!("{what}: the case waited its whole bound"))
}

/// A service whose answers to a publish the case gives, one for each request.
#[derive(Debug, Default)]
struct Service {
    answers: Mutex<VecDeque<kr_client::Result<PublishState>>>,
    publishes: AtomicUsize,
    /// A record to read at each request, and what it held of `SIGN_IN` then.
    watching: Mutex<Option<Arc<Record>>>,
    row_at_the_request: Mutex<Vec<Option<record::Row>>>,
    /// Where the next request waits, once it has left, until the case lets it go.
    gate: Mutex<Option<Arc<TokenGate>>>,
}

impl Service {
    fn publishes(&self) -> usize {
        self.publishes.load(Ordering::SeqCst)
    }

    /// The next request waits for the case before the service answers it. The receiver says that
    /// the request has reached the wait, and the gate lets it go.
    fn holds_the_next_request(&self) -> (watch::Receiver<bool>, Arc<TokenGate>) {
        let gate = TokenGate::new();
        *self.gate.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&gate));
        (gate.reached.subscribe(), gate)
    }

    /// Reads what `record` holds for the sign-in "one" at each request from now on.
    fn watches(&self, record: Arc<Record>) {
        *self.watching.lock().unwrap_or_else(PoisonError::into_inner) = Some(record);
    }

    fn rows_at_the_requests(&self) -> Vec<Option<record::Row>> {
        self.row_at_the_request
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl MachineService for Service {
    fn list<'a>(&'a self, _access: &'a AccountToken) -> ServiceFuture<'a, MachineList> {
        Box::pin(async { Err(cut()) })
    }

    fn publish<'a>(
        &'a self,
        _access: &'a AccountToken,
        _request: &'a PublishRequest,
    ) -> ServiceFuture<'a, PublishState> {
        Box::pin(async move {
            self.publishes.fetch_add(1, Ordering::SeqCst);
            let gate = self
                .gate
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some(gate) = gate {
                gate.reached.send_replace(true);
                within("the held request", gate.release.notified()).await;
            }
            let record = self
                .watching
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            if let Some(record) = record {
                let row = record.row_of("one").expect("the record reads");
                self.row_at_the_request
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(row);
            }
            self.answers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .pop_front()
                .unwrap_or_else(|| Err(cut()))
        })
    }

    fn remove<'a>(
        &'a self,
        _access: &'a AccountToken,
        _listing: &'a ListingId,
    ) -> ServiceFuture<'a, ()> {
        Box::pin(async { Err(cut()) })
    }
}

/// A sign-in the case moves: the grant it holds, and the refusals its tokens meet.
struct Account {
    mark: Mutex<GrantMark>,
    changes: watch::Sender<bool>,
    refusals: Mutex<VecDeque<ClientError>>,
    /// How many tokens the keeper has asked for, which a case can wait on.
    tokens: watch::Sender<usize>,
    offers: Mutex<Option<bool>>,
    /// The sign-ins the host owes the service an ending for, beside the one it holds.
    owed: Mutex<Vec<String>>,
    /// Where the next token waits for the case before it reads the sign-in the host holds.
    gate: Mutex<Option<Arc<TokenGate>>>,
    /// Where the next read of the endings that are owed waits for what an earlier run left to be
    /// settled, which is when the service takes the endings it was sent.
    settling: Mutex<Option<Arc<TokenGate>>>,
    /// What the account publishes of the sign-in, which a refresh of another caller changes.
    statuses: watch::Sender<AccountStatus>,
    /// Whether the read of the endings that are owed publishes the account's state again and then
    /// fails, as a recovery does that cannot write what it settled.
    cannot_read_the_endings: AtomicBool,
    /// How many reads of the sign-ins the host holds or owes an ending for have begun.
    reads: AtomicUsize,
    /// Where the next read waits, after it has read, until the case lets it return what it read.
    answer_gate: Mutex<Option<Arc<TokenGate>>>,
    /// What a read of the sign-ins held lists instead of what the mark says, when a case sets it.
    listed: Mutex<Option<Vec<String>>>,
    /// How many reads of the service's public metadata have begun.
    offer_reads: AtomicUsize,
    /// How many times the keeper has sent the owed endings again.
    sends: AtomicUsize,
    /// Whether the service takes the endings a send gives it: until it does, a send reaches nothing
    /// and every ending stays owed.
    service_takes_endings: AtomicBool,
}

/// Where a token, a request or a read waits until the case lets it go.
#[derive(Debug)]
struct TokenGate {
    reached: watch::Sender<bool>,
    release: Notify,
}

impl TokenGate {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            reached: watch::channel(false).0,
            release: Notify::new(),
        })
    }
}

impl Account {
    fn holding(mark: GrantMark) -> Self {
        Self {
            mark: Mutex::new(mark),
            changes: watch::channel(false).0,
            refusals: Mutex::default(),
            tokens: watch::channel(0).0,
            offers: Mutex::new(Some(true)),
            owed: Mutex::default(),
            gate: Mutex::default(),
            settling: Mutex::default(),
            statuses: watch::channel(AccountStatus::SignedOut).0,
            cannot_read_the_endings: AtomicBool::new(false),
            reads: AtomicUsize::new(0),
            answer_gate: Mutex::default(),
            listed: Mutex::default(),
            offer_reads: AtomicUsize::new(0),
            sends: AtomicUsize::new(0),
            service_takes_endings: AtomicBool::new(false),
        }
    }

    /// From now on the service takes every ending that a send gives it. Until a case says so, the
    /// service is out of reach, and a send leaves every ending owed.
    fn service_is_back(&self) {
        self.service_takes_endings.store(true, Ordering::SeqCst);
    }

    /// How many times the keeper has sent the owed endings again.
    fn sends(&self) -> usize {
        self.sends.load(Ordering::SeqCst)
    }

    /// From now on a read of the endings that are owed publishes the account's state again, with
    /// the value it has, and then fails.
    fn cannot_read_the_endings(&self) {
        self.cannot_read_the_endings.store(true, Ordering::SeqCst);
    }

    /// From now on a read of the endings that are owed works again.
    fn can_read_the_endings(&self) {
        self.cannot_read_the_endings.store(false, Ordering::SeqCst);
    }

    /// How many reads of the sign-ins the host holds or owes an ending for have begun.
    fn reads(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }

    /// The next read reads what the host holds and owes, and then waits for the case before it
    /// returns that answer, as a read does that the account's lock holds up. The receiver says that
    /// the read has reached the wait, and the gate lets it return.
    fn holds_the_answer_of_the_next_read(&self) -> (watch::Receiver<bool>, Arc<TokenGate>) {
        let gate = TokenGate::new();
        *self
            .answer_gate
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&gate));
        (gate.reached.subscribe(), gate)
    }

    /// The ending of the sign-in named `sign_in` leaves the queue, because the service took it or
    /// because the queue dropped it by its age or its limit of sixteen, and nothing says so.
    fn leaves_the_queue_by_its_age(&self, sign_in: &str) {
        self.owed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|owed| owed != sign_in);
    }

    /// The account reads the address of the sign-in the host holds, as it does some time after
    /// the sign-in was kept: the sign-in and its scopes are the same, and the state is published.
    fn reads_the_address_of_the_sign_in(&self, sign_in: &str) {
        *self.mark.lock().unwrap_or_else(PoisonError::into_inner) =
            GrantMark::of_sign_in_with_address(sign_in, &[], "someone@example.test");
        self.statuses.send_replace(AccountStatus::SignedIn {
            email: Some("someone@example.test".to_owned()),
            name: None,
            scopes: Vec::new(),
            generation: sign_in.to_owned(),
        });
    }

    /// The next read of the endings that are owed waits while what an earlier run left is settled,
    /// as the host's account does before it reads its queue; when the case lets it go, the service
    /// has taken every ending that was owed. The receiver says that the read has reached the wait.
    fn settles_before_the_next_read(&self) -> (watch::Receiver<bool>, Arc<TokenGate>) {
        let gate = TokenGate::new();
        *self.settling.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&gate));
        (gate.reached.subscribe(), gate)
    }

    /// The service ended the sign-in, as a refresh made for another caller learned: the account
    /// publishes the state, and no change of the account begins or ends.
    fn is_ended_by_the_service(&self) {
        *self.mark.lock().unwrap_or_else(PoisonError::into_inner) = GrantMark::signed_out();
        self.statuses.send_replace(AccountStatus::Ended);
    }

    /// The next token waits for the case before it reads the sign-in. The receiver says that the
    /// token has reached the wait, and the gate lets it go.
    fn holds_the_next_token(&self) -> (watch::Receiver<bool>, Arc<TokenGate>) {
        let gate = TokenGate::new();
        *self.gate.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&gate));
        (gate.reached.subscribe(), gate)
    }

    /// The service has not acknowledged the ending of the sign-in named `sign_in`.
    fn owes_an_ending_for(&self, sign_in: &str) {
        self.owed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(sign_in.to_owned());
    }

    /// The host is signed in again, as another grant.
    fn signs_in_as(&self, generation: &str) {
        *self.mark.lock().unwrap_or_else(PoisonError::into_inner) =
            GrantMark::of_sign_in(generation);
        // The change begins and ends: the gate rises and falls.
        self.changes.send_replace(true);
        self.changes.send_replace(false);
    }

    /// What the mark reads from now on, with no signal of any kind: a grant written, or a store
    /// that can be read or not.
    fn the_mark_reads(&self, mark: GrantMark) {
        *self.mark.lock().unwrap_or_else(PoisonError::into_inner) = mark;
    }

    /// The account publishes its state again, with the value it has.
    fn publishes_the_state_again(&self) {
        self.statuses.send_modify(|_| {});
    }

    /// From now on a read of the sign-ins held lists `sign_ins`, whatever the mark says: what the
    /// store holds while the mark cannot be read.
    fn lists_as_held(&self, sign_ins: &[&str]) {
        *self.listed.lock().unwrap_or_else(PoisonError::into_inner) = Some(
            sign_ins
                .iter()
                .map(|sign_in| (*sign_in).to_owned())
                .collect(),
        );
    }

    /// A sign-out begins: the gate rises, the state is published as signed out, and the ending of
    /// `sign_in` is owed until the service takes it in the send.
    fn begins_a_sign_out(&self, sign_in: &str) {
        self.changes.send_replace(true);
        *self.mark.lock().unwrap_or_else(PoisonError::into_inner) = GrantMark::signed_out();
        self.owes_an_ending_for(sign_in);
        self.statuses.send_replace(AccountStatus::SignedOut);
    }

    /// A change of the account begins: the gate rises, and nothing else is published.
    fn raises_the_gate(&self) {
        self.changes.send_replace(true);
    }

    /// The send of the sign-out reaches the service, which takes the ending of `sign_in`, and the
    /// gate falls. Nothing else is published.
    fn ends_the_sign_out(&self, sign_in: &str) {
        self.leaves_the_queue_by_its_age(sign_in);
        self.changes.send_replace(false);
    }

    /// How many reads of the service's public metadata the keeper has made.
    fn offer_reads(&self) -> usize {
        self.offer_reads.load(Ordering::SeqCst)
    }

    fn refuses_the_next_token(&self, error: ClientError) {
        self.refusals
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_back(error);
    }

    fn tokens(&self) -> usize {
        *self.tokens.borrow()
    }
}

impl SignIn for Account {
    fn mark(&self) -> GrantMark {
        self.mark
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn changes(&self) -> watch::Receiver<bool> {
        self.changes.subscribe()
    }

    fn statuses(&self) -> watch::Receiver<AccountStatus> {
        self.statuses.subscribe()
    }

    fn token<'a>(&'a self, _origin: &'a str) -> ServiceFuture<'a, TokenOfAccount> {
        Box::pin(async move {
            self.tokens.send_modify(|asked| *asked += 1);
            let gate = self
                .gate
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some(gate) = gate {
                gate.reached.send_replace(true);
                within("the held token", gate.release.notified()).await;
            }
            if let Some(error) = self
                .refusals
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .pop_front()
            {
                return Err(error);
            }
            Ok(TokenOfAccount {
                token: AccountToken::new("a-token")?,
                account_id: ACCOUNT.to_owned(),
                // The sign-in the host holds, as a token read under it names it.
                generation: self.mark().sign_in().unwrap_or("none").to_owned(),
            })
        })
    }

    fn send_owed(&self) -> ServiceFuture<'_, usize> {
        Box::pin(async move {
            self.sends.fetch_add(1, Ordering::SeqCst);
            let mut owed = self.owed.lock().unwrap_or_else(PoisonError::into_inner);
            if self.service_takes_endings.load(Ordering::SeqCst) {
                owed.clear();
            }
            Ok(owed.len())
        })
    }

    fn offers_publish(&self) -> ServiceFuture<'_, bool> {
        Box::pin(async move {
            self.offer_reads.fetch_add(1, Ordering::SeqCst);
            (*self.offers.lock().unwrap_or_else(PoisonError::into_inner)).ok_or_else(cut)
        })
    }

    fn held(&self) -> ServiceFuture<'_, Vec<String>> {
        Box::pin(async move {
            self.reads.fetch_add(1, Ordering::SeqCst);
            if self.cannot_read_the_endings.load(Ordering::SeqCst) {
                self.statuses.send_modify(|_| {});
                return Err(cut());
            }
            let settling = self
                .settling
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some(settling) = settling {
                settling.reached.send_replace(true);
                within(
                    "the settling of what an earlier run left",
                    settling.release.notified(),
                )
                .await;
                self.owed
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clear();
            }
            let mut held: Vec<String> = self
                .listed
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
                .unwrap_or_else(|| {
                    self.mark()
                        .sign_in()
                        .map(str::to_owned)
                        .into_iter()
                        .collect()
                });
            held.extend(
                self.owed
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .iter()
                    .cloned(),
            );
            let answer_gate = self
                .answer_gate
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some(gate) = answer_gate {
                gate.reached.send_replace(true);
                within("the answer of the held read", gate.release.notified()).await;
            }
            Ok(held)
        })
    }
}

/// The clock of the keeper's cases: a held clock, and waits that a case ends. Every wait that the
/// keeper asked for is listed by [`PacedTimer::asked_for`]; a wait that the keeper dropped, because
/// an account signal ended it first, is no wait that a case can end any more.
#[derive(Debug)]
struct PacedTimer {
    clock: Arc<HeldTimer>,
    waits: Mutex<Vec<PacedWait>>,
    asked: Notify,
}

#[derive(Debug)]
struct PacedWait {
    duration: Duration,
    release: Arc<Notify>,
    /// Whether the keeper still waits on it.
    live: Arc<AtomicBool>,
    /// Whether a case has taken it to end.
    taken: bool,
}

/// Says, when it is dropped, that the wait it belongs to is over for the keeper.
struct EndsWait(Arc<AtomicBool>);

impl Drop for EndsWait {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl PacedTimer {
    fn held() -> Arc<Self> {
        Arc::new(Self {
            clock: HeldTimer::held(),
            waits: Mutex::default(),
            asked: Notify::new(),
        })
    }

    fn advance(&self, by: Duration) {
        self.clock.advance(by);
    }

    fn advance_day(&self, by: Duration) {
        self.clock.advance_day(by);
    }

    /// The length of every wait the keeper has asked for, those it dropped too.
    fn asked_for(&self) -> Vec<Duration> {
        self.waits
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .map(|wait| wait.duration)
            .collect()
    }

    /// The oldest wait that the keeper still waits on and that no case has taken: its length, and
    /// what ends it.
    async fn next_wait(&self) -> (Duration, Arc<Notify>) {
        loop {
            {
                let mut waits = self.waits.lock().unwrap_or_else(PoisonError::into_inner);
                if let Some(wait) = waits
                    .iter_mut()
                    .find(|wait| !wait.taken && wait.live.load(Ordering::SeqCst))
                {
                    wait.taken = true;
                    return (wait.duration, Arc::clone(&wait.release));
                }
            }
            self.asked.notified().await;
        }
    }
}

impl Timer for PacedTimer {
    fn sleep(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        let release = Arc::new(Notify::new());
        let live = Arc::new(AtomicBool::new(true));
        self.waits
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(PacedWait {
                duration,
                release: Arc::clone(&release),
                live: Arc::clone(&live),
                taken: false,
            });
        self.asked.notify_one();
        let ends = EndsWait(live);
        Box::pin(async move {
            let _ends = ends;
            release.notified().await;
        })
    }

    fn now(&self) -> Instant {
        self.clock.now()
    }

    fn unix_ms(&self) -> u64 {
        self.clock.unix_ms()
    }
}

/// A keeper over the stand-ins, not yet started.
struct Rig {
    keeper: Keeper,
    service: Arc<Service>,
    account: Arc<Account>,
    timer: Arc<PacedTimer>,
    record: Arc<Record>,
    directory: tempfile::TempDir,
}

fn rig_over(account: Account, answers: Vec<kr_client::Result<PublishState>>) -> Rig {
    let directory = tempfile::tempdir().expect("a directory");
    let record = Arc::new(Record::open(directory.path()).expect("a new record opens"));
    rig_with(account, answers, directory, record)
}

/// A keeper over a record that is already open, kept in `directory`.
fn rig_with(
    account: Account,
    answers: Vec<kr_client::Result<PublishState>>,
    directory: tempfile::TempDir,
    record: Arc<Record>,
) -> Rig {
    let service = Arc::new(Service {
        answers: Mutex::new(answers.into()),
        ..Service::default()
    });
    let account = Arc::new(account);
    let timer = PacedTimer::held();
    let keeper = Keeper::new(
        Arc::clone(&service) as Arc<dyn MachineService>,
        "https://account.example".to_owned(),
        Arc::clone(&account) as Arc<dyn SignIn>,
        Arc::clone(&timer) as Arc<dyn Timer>,
        Arc::clone(&record),
    );
    Rig {
        keeper,
        service,
        account,
        timer,
        record,
        directory,
    }
}

/// A keeper for a host that is signed in.
fn rig(answers: Vec<kr_client::Result<PublishState>>) -> Rig {
    rig_over(Account::holding(GrantMark::of_sign_in("one")), answers)
}

impl Rig {
    fn run(&self) {
        self.keeper.run(EndpointKey::from_bytes([7; 32]));
    }

    /// The row the record holds for the sign-in named `sign_in`, which the case expects to stand.
    fn row(&self, sign_in: &str) -> record::Row {
        self.keeper
            .row_of(sign_in)
            .expect("the record reads")
            .unwrap_or_else(|| panic!("the record holds no row for {sign_in}"))
    }

    /// Waits until the keeper has begun its `count`th wait.
    async fn waits(&self, count: u64) {
        let mut looks = self.keeper.looks();
        within("the keeper's wait", looks.wait_for(|looks| *looks >= count))
            .await
            .expect("the keeper is alive");
    }

    /// Lets the timed wait that the keeper asked for, which must be `of`, end after the clock
    /// moved by it.
    async fn lets_the_wait_end(&self, of: Duration) {
        let (asked, release) = within("a timed wait", self.timer.next_wait()).await;
        assert_eq!(asked, of);
        self.timer.advance(of);
        release.notify_one();
    }
}

/* ---- The table: what follows each answer ---------------------------------------------------- */

#[test]
fn listed_waits_for_a_change_of_the_grant() {
    assert_eq!(next_after(Answer::Listed), Next::OnChange);
}

#[test]
fn removed_waits_for_a_change_of_the_grant() {
    assert_eq!(next_after(Answer::Removed), Next::OnChange);
}

#[test]
fn full_is_asked_again_after_the_standing_retry() {
    assert_eq!(next_after(Answer::Full), Next::After(STANDING_RETRY));
    assert_eq!(STANDING_RETRY, Duration::from_secs(300));
}

#[test]
fn a_failed_or_cut_request_is_asked_again_after_the_standing_retry() {
    assert_eq!(next_after(Answer::Failed), Next::After(STANDING_RETRY));
}

#[test]
fn a_refused_sign_in_is_asked_again_after_the_standing_retry() {
    assert_eq!(
        next_after(Answer::SignInRefused),
        Next::After(STANDING_RETRY)
    );
}

#[test]
fn a_cancelled_try_is_asked_again_after_the_least_gap() {
    assert_eq!(next_after(Answer::Cancelled), Next::After(MIN_ASK_GAP));
    assert_eq!(MIN_ASK_GAP, Duration::from_secs(60));
}

#[test]
fn a_configuration_that_names_no_account_service_waits_for_a_change_of_the_grant() {
    assert_eq!(next_after(Answer::NotConfigured), Next::OnChange);
}

#[test]
fn a_sign_in_without_the_scope_waits_for_a_change_of_the_grant() {
    assert_eq!(next_after(Answer::NoScope), Next::OnChange);
}

#[test]
fn a_service_that_does_not_offer_the_scope_waits_for_a_change_of_the_grant() {
    assert_eq!(next_after(Answer::NotOffered), Next::OnChange);
}

/* ---- The look: when a try is made ----------------------------------------------------------- */

#[test]
fn with_no_trigger_and_nothing_due_the_keeper_makes_no_try() {
    let now = Instant::now();
    assert_eq!(step(now, None, false, None), Step::Wait(None));
    assert_eq!(
        step(now, Some(now - MIN_ASK_GAP), false, None),
        Step::Wait(None)
    );
}

#[test]
fn a_trigger_with_no_try_before_it_is_tried_at_once() {
    assert_eq!(step(Instant::now(), None, true, None), Step::Try);
}

#[test]
fn a_trigger_inside_the_gap_waits_for_the_rest_of_it() {
    let now = Instant::now() + Duration::from_secs(1000);
    let last = now - Duration::from_secs(10);
    assert_eq!(
        step(now, Some(last), true, None),
        Step::Wait(Some(Duration::from_secs(50)))
    );
    assert_eq!(
        step(now, Some(now - MIN_ASK_GAP), true, None),
        Step::Try,
        "a try that began a whole gap ago leaves the next free"
    );
}

#[test]
fn an_answer_that_asks_for_a_later_try_is_waited_for_until_it_is_due() {
    let now = Instant::now() + Duration::from_secs(1000);
    let last = now - Duration::from_secs(120);
    assert_eq!(
        step(now, Some(last), false, Some(now + STANDING_RETRY)),
        Step::Wait(Some(STANDING_RETRY))
    );
    assert_eq!(step(now, Some(last), false, Some(now)), Step::Try);
}

#[test]
fn a_due_time_inside_the_gap_waits_for_the_gap() {
    let now = Instant::now() + Duration::from_secs(1000);
    let last = now - Duration::from_secs(5);
    assert_eq!(
        step(now, Some(last), false, Some(now)),
        Step::Wait(Some(Duration::from_secs(55)))
    );
}

/* ---- The keeper over the stand-ins ---------------------------------------------------------- */

#[tokio::test]
async fn a_listed_answer_ends_the_asking_until_the_grant_changes() {
    let rig = rig(vec![Ok(PublishState::Listed), Ok(PublishState::Listed)]);
    rig.run();
    rig.waits(1).await;
    assert_eq!(rig.service.publishes(), 1);
    assert_eq!(
        rig.timer.asked_for(),
        [STANDING_RETRY],
        "after a success only the pace runs, and it asks for no request"
    );
    let observed = rig.keeper.observed();
    assert_eq!(observed.last, Some(Answer::Listed));
    assert_eq!(observed.sign_in.as_deref(), Some("one"));
    let row = rig.row("one");
    assert_eq!(row.last_result, Some(Confirmed::Listed));
    assert!(row.last_accepted_ms.is_some());

    // The same grant is not asked for again, however long the keeper is left.
    rig.timer.advance(Duration::from_secs(3600));
    tokio::task::yield_now().await;
    assert_eq!(rig.service.publishes(), 1);
    assert_eq!(rig.timer.asked_for(), [STANDING_RETRY]);

    // Another grant is a trigger, and the hour that passed leaves the gap behind.
    rig.account.signs_in_as("two");
    rig.waits(2).await;
    assert_eq!(rig.service.publishes(), 2);
    assert_eq!(rig.timer.asked_for(), [STANDING_RETRY, STANDING_RETRY]);
}

#[tokio::test]
async fn two_tries_are_a_gap_apart_whatever_woke_the_keeper() {
    let rig = rig(vec![Ok(PublishState::Listed), Ok(PublishState::Listed)]);
    rig.run();
    rig.waits(1).await;
    assert_eq!(rig.service.publishes(), 1);

    rig.account.signs_in_as("two");
    rig.waits(2).await;
    assert_eq!(rig.service.publishes(), 1, "the gap has not passed");
    rig.lets_the_wait_end(MIN_ASK_GAP).await;
    rig.waits(3).await;
    assert_eq!(rig.service.publishes(), 2);
}

#[tokio::test]
async fn a_removed_answer_ends_the_asking_and_is_not_an_accepted_listing() {
    let rig = rig(vec![Ok(PublishState::Removed)]);
    rig.run();
    rig.waits(1).await;
    assert_eq!(rig.service.publishes(), 1);
    assert_eq!(rig.timer.asked_for(), [STANDING_RETRY]);
    assert_eq!(rig.keeper.observed().last, Some(Answer::Removed));
    let row = rig.row("one");
    assert_eq!(row.last_result, Some(Confirmed::Removed));
    assert_eq!(row.last_accepted_ms, None);

    // One pace ends: the look that follows asks for no token and sends no request.
    rig.lets_the_wait_end(STANDING_RETRY).await;
    rig.waits(2).await;
    the_keeper_has_every_turn_it_can_take().await;
    assert_eq!(rig.account.tokens(), 1, "the pace asked for a token");
    assert_eq!(rig.service.publishes(), 1, "the pace sent a request");
}

#[tokio::test]
async fn a_full_answer_is_asked_again_every_standing_retry_until_the_account_has_room() {
    let rig = rig(vec![
        Ok(PublishState::Full),
        Ok(PublishState::Full),
        Ok(PublishState::Listed),
    ]);
    rig.run();
    rig.lets_the_wait_end(STANDING_RETRY).await;
    rig.waits(2).await;
    assert_eq!(rig.service.publishes(), 2);
    assert_eq!(rig.keeper.observed().last, Some(Answer::Full));
    rig.lets_the_wait_end(STANDING_RETRY).await;
    rig.waits(3).await;
    assert_eq!(rig.service.publishes(), 3);
    assert_eq!(rig.keeper.observed().last, Some(Answer::Listed));
}

#[tokio::test]
async fn a_cut_request_is_asked_again_after_the_standing_retry_and_leaves_no_acceptance() {
    let rig = rig(vec![Err(cut()), Ok(PublishState::Listed)]);
    rig.run();
    let (asked, release) = within("a timed wait", rig.timer.next_wait()).await;
    assert_eq!(asked, STANDING_RETRY);
    // Before the retry the cut request has left nothing accepted.
    assert_eq!(rig.service.publishes(), 1);
    assert_eq!(rig.keeper.observed().last, Some(Answer::Failed));
    let before = rig.row("one");
    assert_eq!((before.last_result, before.last_accepted_ms), (None, None));

    rig.timer.advance(asked);
    release.notify_one();
    rig.waits(2).await;
    assert_eq!(rig.service.publishes(), 2);
    assert_eq!(rig.keeper.observed().last, Some(Answer::Listed));
    assert!(rig.row("one").last_accepted_ms.is_some());
}

#[tokio::test]
async fn a_failed_request_is_what_the_keeper_has_seen_and_accepts_nothing() {
    let rig = rig(vec![Err(refused(ErrorCode::UpstreamUnavailable, None))]);
    rig.run();
    let (asked, _release) = within("a timed wait", rig.timer.next_wait()).await;
    assert_eq!(asked, STANDING_RETRY);
    assert_eq!(rig.keeper.observed().last, Some(Answer::Failed));
    let row = rig.row("one");
    assert_eq!((row.last_result, row.last_accepted_ms), (None, None));
}

#[tokio::test]
async fn a_service_that_says_to_sign_in_again_is_asked_again_after_the_standing_retry() {
    let rig = rig(vec![
        Err(refused(ErrorCode::PermissionDenied, Some(SIGN_IN_REQUIRED))),
        Ok(PublishState::Listed),
    ]);
    rig.run();
    rig.lets_the_wait_end(STANDING_RETRY).await;
    rig.waits(2).await;
    assert_eq!(rig.service.publishes(), 2);
    assert_eq!(rig.keeper.observed().last, Some(Answer::Listed));

    let again = rig_over(
        Account::holding(GrantMark::of_sign_in("one")),
        vec![Err(refused(
            ErrorCode::PermissionDenied,
            Some(SIGN_IN_REQUIRED),
        ))],
    );
    again.run();
    let (asked, _release) = within("a timed wait", again.timer.next_wait()).await;
    assert_eq!(asked, STANDING_RETRY);
    assert_eq!(again.keeper.observed().last, Some(Answer::SignInRefused));
}

#[tokio::test]
async fn a_try_that_a_sign_out_cancelled_has_no_result_and_is_asked_again_after_the_least_gap() {
    let rig = rig(vec![Ok(PublishState::Listed)]);
    rig.account
        .refuses_the_next_token(refused(ErrorCode::ResourceUnavailable, None));
    rig.run();
    let (asked, release) = within("a timed wait", rig.timer.next_wait()).await;
    assert_eq!(asked, MIN_ASK_GAP);
    // Before the retry the cancelled try has no result: nothing was sent and nothing is seen.
    assert_eq!(rig.account.tokens(), 1);
    assert_eq!(rig.service.publishes(), 0, "the cancelled try sent nothing");
    assert_eq!(rig.keeper.observed(), Observed::default());

    rig.timer.advance(asked);
    release.notify_one();
    rig.waits(2).await;
    assert_eq!(rig.account.tokens(), 2);
    assert_eq!(rig.service.publishes(), 1);
    assert_eq!(rig.keeper.observed().last, Some(Answer::Listed));
}

#[tokio::test]
async fn a_cancelled_try_leaves_what_the_last_answer_was() {
    let rig = rig(vec![Ok(PublishState::Listed)]);
    rig.run();
    rig.waits(1).await;
    let accepted = rig.row("one").last_accepted_ms;
    assert!(accepted.is_some());

    rig.account
        .refuses_the_next_token(refused(ErrorCode::ResourceUnavailable, None));
    // A sign-in that another replaces leaves its ending owed until the service acknowledges it, so
    // the keeper holds its row.
    rig.account.owes_an_ending_for("one");
    rig.account.signs_in_as("two");
    // The change ends the pace's wait, and the look that follows it asks for the gap: a wait stands
    // after every look, so the case lets one end only once the keeper has begun the second.
    rig.waits(2).await;
    assert_eq!(rig.timer.asked_for(), [STANDING_RETRY, MIN_ASK_GAP]);
    // The gap passes, the try meets the refusal and is cancelled, and it asks again after a gap.
    rig.lets_the_wait_end(MIN_ASK_GAP).await;
    rig.waits(3).await;
    assert_eq!(rig.account.tokens(), 2);
    assert_eq!(rig.service.publishes(), 1, "the cancelled try sent nothing");
    let observed = rig.keeper.observed();
    assert_eq!(observed.last, Some(Answer::Listed));
    assert_eq!(
        observed.sign_in.as_deref(),
        Some("one"),
        "the cancelled try of the next sign-in said nothing of it"
    );
    assert_eq!(rig.row("one").last_accepted_ms, accepted);
}

#[tokio::test]
async fn an_answer_is_kept_under_the_sign_in_whose_token_carried_the_request() {
    let rig = rig(vec![Err(refused(
        ErrorCode::PermissionDenied,
        Some(SIGN_IN_REQUIRED),
    ))]);
    let (mut reached, gate) = rig.account.holds_the_next_token();
    rig.run();
    within("the token's wait", reached.wait_for(|reached| *reached))
        .await
        .expect("the gate lives");
    // The sign-in is replaced while the token is awaited, so the token reads the new one.
    rig.account.signs_in_as("two");
    gate.release.notify_one();
    rig.waits(1).await;

    assert_eq!(rig.service.publishes(), 1);
    let observed = rig.keeper.observed();
    assert_eq!(observed.sign_in.as_deref(), Some("two"));
    assert_eq!(observed.last, Some(Answer::SignInRefused));
    assert_eq!(rig.keeper.row_of("one").expect("reads"), None);
    let check = rig.keeper.doctor_check(rig.timer.unix_ms());
    assert_eq!(check.status, DoctorStatus::Warning);
    assert_eq!(
        check.detail(),
        "Not confirmed: the service asks for a new sign-in. Sign in again at this computer."
    );
}

#[tokio::test]
async fn a_sign_in_without_the_scope_that_the_service_offers_is_not_asked_again() {
    let rig = rig(Vec::new());
    rig.account
        .refuses_the_next_token(refused(ErrorCode::PermissionDenied, None));
    rig.run();
    rig.waits(1).await;
    assert_eq!(rig.service.publishes(), 0, "no request was made");
    assert_eq!(rig.timer.asked_for(), [STANDING_RETRY]);
    assert_eq!(rig.keeper.observed().last, Some(Answer::NoScope));

    // One pace ends: the look that follows asks for no token and reads nothing of the service.
    let reads = rig.account.offer_reads();
    rig.lets_the_wait_end(STANDING_RETRY).await;
    rig.waits(2).await;
    the_keeper_has_every_turn_it_can_take().await;
    assert_eq!(rig.account.tokens(), 1, "the pace asked for a token");
    assert_eq!(
        rig.account.offer_reads(),
        reads,
        "the pace read the metadata"
    );
    assert_eq!(rig.service.publishes(), 0, "the pace sent a request");
}

#[tokio::test]
async fn a_service_that_does_not_offer_the_scope_is_not_asked_again() {
    let rig = rig(Vec::new());
    *rig.account.offers.lock().expect("the stand-in") = Some(false);
    rig.account
        .refuses_the_next_token(refused(ErrorCode::PermissionDenied, None));
    rig.run();
    rig.waits(1).await;
    assert_eq!(rig.service.publishes(), 0);
    assert_eq!(rig.timer.asked_for(), [STANDING_RETRY]);
    assert_eq!(rig.keeper.observed().last, Some(Answer::NotOffered));

    // One pace ends: the look that follows asks for no token and reads nothing of the service.
    let reads = rig.account.offer_reads();
    rig.lets_the_wait_end(STANDING_RETRY).await;
    rig.waits(2).await;
    the_keeper_has_every_turn_it_can_take().await;
    assert_eq!(rig.account.tokens(), 1, "the pace asked for a token");
    assert_eq!(
        rig.account.offer_reads(),
        reads,
        "the pace read the metadata"
    );
    assert_eq!(rig.service.publishes(), 0, "the pace sent a request");
}

#[tokio::test]
async fn a_read_of_the_offered_scopes_that_failed_is_asked_again_after_the_standing_retry() {
    let rig = rig(Vec::new());
    *rig.account.offers.lock().expect("the stand-in") = None;
    rig.account
        .refuses_the_next_token(refused(ErrorCode::PermissionDenied, None));
    rig.run();
    let (asked, _release) = within("a timed wait", rig.timer.next_wait()).await;
    assert_eq!(asked, STANDING_RETRY);
    assert_eq!(rig.keeper.observed().last, Some(Answer::Failed));
}

#[tokio::test]
async fn a_host_that_is_signed_out_asks_for_no_token_and_lists_nothing() {
    let rig = rig_over(Account::holding(GrantMark::signed_out()), Vec::new());
    rig.run();
    rig.waits(1).await;
    assert_eq!(rig.account.tokens(), 0);
    assert_eq!(rig.service.publishes(), 0);
    assert_eq!(rig.keeper.observed(), Observed::default());

    // Its next sign-in is a trigger.
    rig.account.signs_in_as("two");
    rig.waits(2).await;
    assert_eq!(rig.account.tokens(), 1);
}

#[tokio::test]
async fn dropping_the_keeper_ends_the_task_at_its_next_wait_and_never_aborts_it() {
    let rig = rig(vec![Ok(PublishState::Listed)]);
    let (mut reached, request) = rig.service.holds_the_next_request();
    rig.run();
    within("the request's wait", reached.wait_for(|reached| *reached))
        .await
        .expect("the gate lives");
    let shared = Arc::clone(&rig.keeper.shared);
    assert!(
        Arc::strong_count(&shared) >= 2,
        "the task holds the keeper's state"
    );

    // The keeper is dropped while the request is out, and the request is let go afterwards: a
    // task that the drop aborted never reads the answer.
    drop(rig.keeper);
    request.release.notify_one();
    within("the task's end", async {
        while Arc::strong_count(&shared) > 1 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert_eq!(shared.observed().last, Some(Answer::Listed));
    let row = rig
        .record
        .row_of("one")
        .expect("the record reads")
        .expect("the row stands");
    assert_eq!(row.last_result, Some(Confirmed::Listed));
    assert!(row.last_accepted_ms.is_some());
    assert_eq!(rig.service.publishes(), 1);
}

#[tokio::test]
async fn a_keeper_dropped_during_a_look_starts_no_try_after_it() {
    let account = Account::holding(GrantMark::of_sign_in("one"));
    let (mut reached, settling) = account.settles_before_the_next_read();
    let rig = rig_over(account, vec![Ok(PublishState::Listed)]);
    rig.run();
    within("the look's wait", reached.wait_for(|reached| *reached))
        .await
        .expect("the gate lives");
    let shared = Arc::clone(&rig.keeper.shared);
    drop(rig.keeper);

    // The sign-in is held and untried, so a keeper that was not stopped would try now.
    settling.release.notify_one();
    within("the task's end", async {
        while Arc::strong_count(&shared) > 1 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert_eq!(rig.service.publishes(), 0, "no try began after the drop");
    assert_eq!(rig.account.tokens(), 0);
}

/* ---- What the keeper writes down ------------------------------------------------------------ */

#[tokio::test]
async fn a_row_is_written_before_the_request_leaves_and_names_the_sign_in() {
    let rig = rig(vec![Ok(PublishState::Listed)]);
    rig.service.watches(Arc::clone(&rig.record));
    let sent_at = rig.timer.unix_ms();
    rig.run();
    rig.waits(1).await;

    let seen = rig.service.rows_at_the_requests();
    assert_eq!(seen.len(), 1, "one request left");
    let at_the_request = seen[0]
        .clone()
        .expect("the row stood when the request left");
    assert_eq!(at_the_request.sign_in, "one");
    assert_eq!(at_the_request.service, "https://account.example");
    assert_eq!(
        (at_the_request.first_sent_ms, at_the_request.last_sent_ms),
        (sent_at, sent_at)
    );
    assert_eq!(
        (at_the_request.last_result, at_the_request.last_accepted_ms),
        (None, None),
        "nothing was confirmed before the service answered"
    );
    let after = rig.row("one");
    assert_eq!(after.last_result, Some(Confirmed::Listed));
    assert_eq!(after.last_accepted_ms, Some(sent_at));
}

#[tokio::test]
async fn the_first_time_is_kept_and_a_request_that_was_cut_leaves_what_the_service_confirmed() {
    let rig = rig(vec![
        Ok(PublishState::Full),
        Err(cut()),
        Ok(PublishState::Listed),
    ]);
    let first = rig.timer.unix_ms();
    rig.run();
    // The service answers first, so the row holds a confirmed answer before any request is cut.
    let (asked, release) = within("a timed wait", rig.timer.next_wait()).await;
    assert_eq!(asked, STANDING_RETRY);
    let answered = rig.row("one");
    assert_eq!(
        (answered.first_sent_ms, answered.last_sent_ms),
        (first, first)
    );
    assert_eq!(answered.last_result, Some(Confirmed::Full));
    let step = u64::try_from(asked.as_millis()).expect("a small number");

    rig.timer.advance(asked);
    rig.timer.advance_day(asked);
    release.notify_one();
    let (asked, release) = within("a timed wait", rig.timer.next_wait()).await;
    assert_eq!(asked, STANDING_RETRY);
    let after_the_cut = rig.row("one");
    assert_eq!(
        (after_the_cut.first_sent_ms, after_the_cut.last_sent_ms),
        (first, first + step),
        "the cut request was about to leave"
    );
    assert_eq!(
        (after_the_cut.last_result, after_the_cut.last_accepted_ms),
        (Some(Confirmed::Full), None),
        "a request that went unanswered leaves what the service confirmed"
    );

    rig.timer.advance(asked);
    rig.timer.advance_day(asked);
    release.notify_one();
    rig.waits(3).await;
    let later = rig.row("one");
    assert_eq!(later.first_sent_ms, first, "the first time never changes");
    assert_eq!(later.last_sent_ms, first + 2 * step);
    assert_eq!(later.last_result, Some(Confirmed::Listed));
}

#[tokio::test]
async fn a_request_whose_row_could_not_be_written_is_not_sent() {
    let rig = rig(vec![Ok(PublishState::Listed)]);
    Connection::open(rig.directory.path().join(record::MACHINE_LISTING_RECORD))
        .expect("opens the record's file")
        .execute_batch("DROP TABLE machine_listing;")
        .expect("takes the table away");
    rig.run();
    let (asked, _release) = within("a timed wait", rig.timer.next_wait()).await;

    assert_eq!(asked, STANDING_RETRY);
    assert_eq!(rig.service.publishes(), 0, "nothing left the computer");
    assert_eq!(rig.keeper.observed().last, Some(Answer::Failed));
}

#[tokio::test]
async fn a_row_goes_when_the_host_neither_holds_its_sign_in_nor_owes_an_ending_for_it() {
    let directory = tempfile::tempdir().expect("a directory");
    let record = Arc::new(Record::open(directory.path()).expect("a new record opens"));
    record
        .sending("gone", "https://account.example", 5)
        .expect("a row");
    record
        .sending("owed", "https://account.example", 6)
        .expect("a row");
    let account = Account::holding(GrantMark::of_sign_in("one"));
    account.owes_an_ending_for("owed");
    let rig = rig_with(account, vec![Ok(PublishState::Listed)], directory, record);
    rig.run();
    rig.waits(1).await;

    assert_eq!(rig.keeper.row_of("gone").expect("reads"), None);
    assert_eq!(
        rig.row("owed").first_sent_ms,
        6,
        "its ending is not acknowledged"
    );
    assert!(rig.row("one").last_accepted_ms.is_some());
}

#[tokio::test]
async fn a_host_that_is_signed_out_keeps_the_row_of_a_sign_in_it_still_owes_an_ending_for() {
    let directory = tempfile::tempdir().expect("a directory");
    let record = Arc::new(Record::open(directory.path()).expect("a new record opens"));
    record
        .sending("owed", "https://account.example", 6)
        .expect("a row");
    record
        .sending("acknowledged", "https://account.example", 7)
        .expect("a row");
    let account = Account::holding(GrantMark::signed_out());
    account.owes_an_ending_for("owed");
    let rig = rig_with(account, Vec::new(), directory, record);
    rig.run();
    rig.waits(1).await;

    assert_eq!(rig.service.publishes(), 0);
    assert!(rig.keeper.row_of("owed").expect("reads").is_some());
    assert_eq!(rig.keeper.row_of("acknowledged").expect("reads"), None);
}

#[tokio::test]
async fn a_start_signed_out_lets_go_of_a_row_whose_ending_the_service_takes_late() {
    let directory = tempfile::tempdir().expect("a directory");
    let record = Arc::new(Record::open(directory.path()).expect("a new record opens"));
    record
        .sending("owed", "https://account.example", 6)
        .expect("a row");
    let account = Account::holding(GrantMark::signed_out());
    account.owes_an_ending_for("owed");
    let (mut reached, settling) = account.settles_before_the_next_read();
    let rig = rig_with(account, Vec::new(), directory, record);
    rig.run();

    // The first look waits for what the last run left to be settled, and the ending stands.
    within(
        "the first look's wait",
        reached.wait_for(|reached| *reached),
    )
    .await
    .expect("the gate lives");
    assert!(rig.keeper.row_of("owed").expect("reads").is_some());

    // The service takes the ending, and nothing else happens: no change of the account, and no
    // timer but the pace.
    settling.release.notify_one();
    rig.waits(1).await;
    assert_eq!(rig.keeper.row_of("owed").expect("reads"), None);
    assert_eq!(rig.service.publishes(), 0);
    assert_eq!(rig.timer.asked_for(), [STANDING_RETRY]);
}

#[tokio::test]
async fn a_sign_in_that_the_service_ends_during_another_callers_refresh_wakes_the_keeper() {
    let rig = rig(vec![Ok(PublishState::Listed)]);
    rig.run();
    rig.waits(1).await;
    assert!(rig.keeper.row_of("one").expect("reads").is_some());

    // The refresh that found the sign-in ended was made for another caller, so no change of the
    // account begins or ends: the account publishes its state, and the keeper looks again.
    rig.account.is_ended_by_the_service();
    rig.waits(2).await;
    assert_eq!(
        rig.keeper.row_of("one").expect("reads"),
        None,
        "the sign-in is neither held nor owed an ending"
    );
    assert_eq!(rig.timer.asked_for(), [STANDING_RETRY, STANDING_RETRY]);
}

/// What a case lets the keeper do before it reads that nothing more happened: the keeper's task
/// and the case share one thread, so each yield gives the keeper every turn it can take.
const YIELDS: usize = 200;

async fn the_keeper_has_every_turn_it_can_take() {
    for _ in 0..YIELDS {
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn a_try_is_not_followed_by_a_look_of_its_own() {
    let rig = rig(vec![Ok(PublishState::Listed)]);
    rig.run();
    rig.waits(1).await;
    the_keeper_has_every_turn_it_can_take().await;
    assert_eq!(rig.service.publishes(), 1);
    assert_eq!(
        rig.account.reads(),
        1,
        "the keeper read the held sign-ins again after its try"
    );
    assert_eq!(rig.timer.asked_for(), [STANDING_RETRY]);
}

#[tokio::test]
async fn a_change_during_a_try_is_seen_by_the_wait_after_it() {
    let rig = rig(vec![Ok(PublishState::Listed)]);
    let (mut reached, gate) = rig.account.holds_the_next_token();
    rig.run();
    within("the token's wait", reached.wait_for(|reached| *reached))
        .await
        .expect("the gate lives");
    rig.account.signs_in_as("two");
    gate.release.notify_one();
    rig.waits(1).await;
    the_keeper_has_every_turn_it_can_take().await;
    assert_eq!(
        rig.account.reads(),
        2,
        "one look for the start and one for the change that came during its try"
    );
    assert_eq!(
        rig.service.publishes(),
        1,
        "the second sign-in waits for the gap"
    );
    assert_eq!(
        rig.timer.asked_for(),
        [STANDING_RETRY, MIN_ASK_GAP],
        "the first look's wait is set at its end, though the change already stood, and that change \
         ended it at once; the second look asks for the gap"
    );
}

#[tokio::test]
async fn a_fall_of_the_gate_during_a_look_gives_one_more_look() {
    let rig = signed_out_owing("owed");
    let (mut reached, answer) = rig.account.holds_the_answer_of_the_next_read();
    rig.run();
    within("the look's read", reached.wait_for(|reached| *reached))
        .await
        .expect("the gate lives");

    // The read has listed the ending. While the look is under way the send of a sign-out reaches
    // the service, which takes the ending, and the change gate rises and falls.
    rig.account.begins_a_sign_out("owed");
    rig.account.ends_the_sign_out("owed");
    answer.release.notify_one();
    rig.waits(1).await;
    the_keeper_has_every_turn_it_can_take().await;
    assert_eq!(
        rig.account.reads(),
        2,
        "the fall of the gate during the look gave no look"
    );
    assert_eq!(
        rig.keeper.row_of("owed").expect("reads"),
        None,
        "the second look read no ending that is owed"
    );
}

#[tokio::test]
async fn a_sign_in_that_gains_its_address_after_its_listing_is_not_listed_again() {
    let rig = rig(vec![Ok(PublishState::Listed)]);
    rig.run();
    rig.waits(1).await;
    assert_eq!(rig.service.publishes(), 1);

    // The sign-in and its scopes are the same; the account has read the address and publishes the
    // state. Nothing a listing says depends on the address, so the keeper asks for no gap.
    rig.account.reads_the_address_of_the_sign_in("one");
    the_keeper_has_every_turn_it_can_take().await;
    assert_eq!(
        rig.timer.asked_for(),
        [STANDING_RETRY],
        "the keeper asks only for the pace, and no second try"
    );
    assert_eq!(rig.service.publishes(), 1);
    assert_eq!(
        rig.account.reads(),
        1,
        "the state published again for the same sign-in started a look"
    );
}

/// A host signed out, owing the service an ending for `owed` and holding its row.
fn signed_out_owing(owed: &str) -> Rig {
    let directory = tempfile::tempdir().expect("a directory");
    let record = Arc::new(Record::open(directory.path()).expect("a new record opens"));
    record
        .sending(owed, "https://account.example", 1000)
        .expect("a row");
    let account = Account::holding(GrantMark::signed_out());
    account.owes_an_ending_for(owed);
    rig_with(account, Vec::new(), directory, record)
}

#[tokio::test]
async fn after_a_listing_and_when_signed_out_each_pace_ends_with_one_read_and_no_request() {
    for signed_in in [true, false] {
        let rig = if signed_in {
            rig(vec![Ok(PublishState::Listed)])
        } else {
            rig_over(Account::holding(GrantMark::signed_out()), Vec::new())
        };
        let asked = usize::from(signed_in);
        rig.run();
        rig.waits(1).await;
        assert_eq!(rig.account.reads(), 1);
        assert_eq!(
            rig.timer.asked_for(),
            [STANDING_RETRY],
            "the look ended with no wait for the pace (signed in: {signed_in})"
        );
        for (pace, reads) in [(2_u64, 2_usize), (3, 3)] {
            rig.lets_the_wait_end(STANDING_RETRY).await;
            rig.waits(pace).await;
            the_keeper_has_every_turn_it_can_take().await;
            assert_eq!(rig.account.reads(), reads, "one read at each pace");
            assert_eq!(rig.account.tokens(), asked, "no token at a pace");
            assert_eq!(rig.service.publishes(), asked, "no request at a pace");
            assert_eq!(rig.account.offer_reads(), 0, "no read of the metadata");
        }
    }
}

#[tokio::test]
async fn a_look_whose_read_failed_after_a_state_was_published_again_makes_no_try() {
    let account = Account::holding(GrantMark::of_sign_in("one"));
    // Each read of the sign-ins held publishes the same state again and then fails. The stand-in
    // sends no revocation and runs no recovery: it counts the reads.
    account.cannot_read_the_endings();
    let rig = rig_over(account, vec![Ok(PublishState::Listed)]);
    rig.run();
    rig.waits(1).await;
    the_keeper_has_every_turn_it_can_take().await;
    assert_eq!(
        rig.account.reads(),
        1,
        "the stand-in counted one read of the sign-ins held for the one look"
    );
    assert_eq!(
        rig.account.tokens(),
        0,
        "a try is due and a look that could not read makes none"
    );
    assert_eq!(rig.timer.asked_for(), [STANDING_RETRY]);

    // One more read, and still no token, at each pace.
    for (pace, reads) in [(2_u64, 2_usize), (3, 3)] {
        rig.lets_the_wait_end(STANDING_RETRY).await;
        rig.waits(pace).await;
        the_keeper_has_every_turn_it_can_take().await;
        assert_eq!(rig.account.reads(), reads, "one read at each pace");
        assert_eq!(rig.account.tokens(), 0, "no try after a failed read");
    }

    // The store reads again: the try that was due is made, once.
    rig.account.can_read_the_endings();
    rig.lets_the_wait_end(STANDING_RETRY).await;
    rig.waits(4).await;
    the_keeper_has_every_turn_it_can_take().await;
    assert_eq!(rig.account.tokens(), 1);
    assert_eq!(rig.service.publishes(), 1);
}

#[tokio::test]
async fn a_read_that_fails_after_a_good_try_makes_no_second_publish() {
    let rig = rig(vec![Ok(PublishState::Listed), Ok(PublishState::Listed)]);
    rig.run();
    rig.waits(1).await;
    assert_eq!(rig.service.publishes(), 1);

    // The next read fails, as a recovery does that cannot write what it settled.
    rig.account.cannot_read_the_endings();
    rig.lets_the_wait_end(STANDING_RETRY).await;
    rig.waits(2).await;
    the_keeper_has_every_turn_it_can_take().await;
    assert_eq!(rig.account.reads(), 2);
    assert_eq!(
        rig.service.publishes(),
        1,
        "a look that could not read made a second publish"
    );
    assert_eq!(
        rig.account.tokens(),
        1,
        "a look that could not read made a try"
    );
    assert_eq!(
        rig.timer.asked_for(),
        [STANDING_RETRY, STANDING_RETRY],
        "the look that could not read asked for the pace"
    );

    // The read works again for the same sign-in: still one publish.
    rig.account.can_read_the_endings();
    rig.lets_the_wait_end(STANDING_RETRY).await;
    rig.waits(3).await;
    the_keeper_has_every_turn_it_can_take().await;
    assert_eq!(rig.account.reads(), 3);
    assert_eq!(
        rig.service.publishes(),
        1,
        "the recovery of a failed read published the sign-in again"
    );
}

#[tokio::test]
async fn an_ending_the_service_takes_with_no_signal_is_seen_at_the_pace() {
    let rig = signed_out_owing("owed");
    rig.run();
    rig.waits(1).await;
    assert!(rig.keeper.row_of("owed").expect("reads").is_some());
    assert!(
        rig.keeper
            .doctor_check(rig.timer.unix_ms())
            .detail()
            .contains("A sign-out is not settled with the service yet.")
    );

    // The queue lets the ending go and nothing says so: no look at first.
    rig.account.leaves_the_queue_by_its_age("owed");
    the_keeper_has_every_turn_it_can_take().await;
    assert_eq!(rig.account.reads(), 1, "a silent change started a look");
    assert_eq!(rig.timer.asked_for(), [STANDING_RETRY]);
    assert!(rig.keeper.row_of("owed").expect("reads").is_some());

    // One look at the pace: the row and the sentence go.
    rig.lets_the_wait_end(STANDING_RETRY).await;
    rig.waits(2).await;
    the_keeper_has_every_turn_it_can_take().await;
    assert_eq!(rig.account.reads(), 2);
    assert_eq!(rig.keeper.row_of("owed").expect("reads"), None);
    assert!(
        !rig.keeper
            .doctor_check(rig.timer.unix_ms())
            .detail()
            .contains("not settled")
    );
}

#[tokio::test]
async fn a_sign_out_whose_send_the_service_took_is_seen_when_the_gate_falls() {
    let rig = rig(vec![Ok(PublishState::Listed)]);
    rig.run();
    rig.waits(1).await;

    // The sign-out raises the gate and publishes the state before its revocation is sent.
    rig.account.begins_a_sign_out("one");
    rig.waits(2).await;
    assert!(rig.keeper.row_of("one").expect("reads").is_some());
    assert!(
        rig.keeper
            .doctor_check(rig.timer.unix_ms())
            .detail()
            .contains("A sign-out is not settled with the service yet.")
    );

    // The send reaches the service and the gate falls: one look, with no timer released.
    rig.account.ends_the_sign_out("one");
    the_keeper_has_every_turn_it_can_take().await;
    assert_eq!(
        rig.account.reads(),
        3,
        "the fall of the gate started no look"
    );
    assert_eq!(rig.keeper.row_of("one").expect("reads"), None);
    assert!(
        !rig.keeper
            .doctor_check(rig.timer.unix_ms())
            .detail()
            .contains("not settled")
    );
    assert_eq!(
        rig.timer.asked_for(),
        [STANDING_RETRY, STANDING_RETRY, STANDING_RETRY],
        "one pace for each look, and none ended"
    );
}

#[tokio::test]
async fn an_unread_mark_is_not_a_sign_out_and_not_a_change() {
    let rig = rig(vec![Ok(PublishState::Listed), Ok(PublishState::Listed)]);
    rig.run();
    rig.waits(1).await;
    assert_eq!(rig.service.publishes(), 1);

    // The store cannot be read, and the account publishes its state again.
    rig.account.lists_as_held(&["one"]);
    rig.account.the_mark_reads(GrantMark::unread());
    rig.account.publishes_the_state_again();
    the_keeper_has_every_turn_it_can_take().await;
    assert_eq!(rig.account.reads(), 1, "an unread mark started a look");
    assert_eq!(rig.timer.asked_for(), [STANDING_RETRY]);

    // One look at the pace: no token, no request, and the wait is the pace again.
    rig.lets_the_wait_end(STANDING_RETRY).await;
    rig.waits(2).await;
    the_keeper_has_every_turn_it_can_take().await;
    assert_eq!(rig.account.reads(), 2);
    assert_eq!(
        rig.account.tokens(),
        1,
        "a look with an unread mark made a try"
    );
    assert_eq!(rig.timer.asked_for(), [STANDING_RETRY, STANDING_RETRY]);

    // The mark reads again, with no signal: the same sign-in, so the next pace brings no request.
    rig.account.the_mark_reads(GrantMark::of_sign_in("one"));
    rig.lets_the_wait_end(STANDING_RETRY).await;
    rig.waits(3).await;
    the_keeper_has_every_turn_it_can_take().await;
    assert_eq!(rig.account.reads(), 3);
    assert_eq!(
        rig.service.publishes(),
        1,
        "the same sign-in was listed again"
    );
}

#[tokio::test]
async fn a_try_that_is_due_waits_for_a_mark_that_reads_and_the_wait_is_never_zero() {
    let rig = rig(vec![Err(cut()), Ok(PublishState::Listed)]);
    rig.run();
    rig.waits(1).await;
    assert_eq!(rig.service.publishes(), 1);
    assert_eq!(rig.timer.asked_for(), [STANDING_RETRY]);

    // At the time the failed try is due the store cannot be read, while the read of the sign-ins
    // held still lists the sign-in that stands.
    rig.account.lists_as_held(&["one"]);
    rig.account.the_mark_reads(GrantMark::unread());
    rig.lets_the_wait_end(STANDING_RETRY).await;
    rig.waits(2).await;
    the_keeper_has_every_turn_it_can_take().await;
    assert_eq!(
        rig.account.tokens(),
        1,
        "a try was made under an unread mark"
    );
    assert_eq!(rig.service.publishes(), 1);
    assert_eq!(
        rig.timer.asked_for(),
        [STANDING_RETRY, STANDING_RETRY],
        "the wait after an unread look is the pace and not the time that is left"
    );

    // The store reads again with no signal: one request, at the next pace.
    rig.account.the_mark_reads(GrantMark::of_sign_in("one"));
    rig.lets_the_wait_end(STANDING_RETRY).await;
    rig.waits(3).await;
    the_keeper_has_every_turn_it_can_take().await;
    assert_eq!(rig.account.tokens(), 2);
    assert_eq!(rig.service.publishes(), 2);
}

#[tokio::test]
async fn a_sign_in_kept_during_a_look_is_listed_once_under_the_new_sign_in() {
    let account = Account::holding(GrantMark::of_sign_in("one"));
    let (mut reached, answer) = account.holds_the_answer_of_the_next_read();
    let rig = rig_over(
        account,
        vec![Ok(PublishState::Listed), Ok(PublishState::Listed)],
    );
    rig.run();
    within("the look's read", reached.wait_for(|reached| *reached))
        .await
        .expect("the gate lives");

    // A new sign-in is kept while the read waits, and the read answers with the old one.
    rig.account.signs_in_as("two");
    answer.release.notify_one();
    rig.waits(1).await;
    the_keeper_has_every_turn_it_can_take().await;
    assert_eq!(rig.service.publishes(), 1, "one request for the one change");
    assert!(rig.keeper.row_of("two").expect("reads").is_some());
    assert_eq!(rig.account.reads(), 2, "one more look at once");
    assert_eq!(
        rig.timer.asked_for(),
        [STANDING_RETRY, STANDING_RETRY],
        "each look asked for the pace and none for a gap: no second try was due"
    );

    // The pace passes: no second request for the sign-in that was listed.
    rig.lets_the_wait_end(STANDING_RETRY).await;
    rig.waits(3).await;
    the_keeper_has_every_turn_it_can_take().await;
    assert_eq!(rig.service.publishes(), 1, "a second request after the gap");
}

#[tokio::test]
async fn the_check_says_the_sign_in_could_not_be_read_and_never_an_ending_then() {
    let rig = signed_out_owing("owed");
    rig.run();
    rig.waits(1).await;

    // The store cannot be read: the check says so, and neither that nothing is signed in nor an
    // ending.
    rig.account.the_mark_reads(GrantMark::unread());
    let check = rig.keeper.doctor_check(rig.timer.unix_ms());
    assert_eq!(check.status, DoctorStatus::NotApplicable);
    assert_eq!(check.detail(), "This computer's sign-in could not be read.");

    // A look made with an unread mark leaves nothing owed, and the mark then reads as signed out.
    rig.lets_the_wait_end(STANDING_RETRY).await;
    rig.waits(2).await;
    rig.account.the_mark_reads(GrantMark::signed_out());
    assert_eq!(
        rig.keeper.doctor_check(rig.timer.unix_ms()).detail(),
        "This computer is not signed in, so it does not list itself."
    );
}

#[tokio::test]
async fn states_published_again_start_no_look_and_do_not_move_the_pace() {
    let rig = rig(vec![Ok(PublishState::Listed)]);
    rig.run();
    rig.waits(1).await;
    for _ in 0..5 {
        rig.account.publishes_the_state_again();
        rig.account.reads_the_address_of_the_sign_in("one");
        the_keeper_has_every_turn_it_can_take().await;
    }
    assert_eq!(
        rig.account.reads(),
        1,
        "a state published again started a look"
    );
    assert_eq!(
        rig.timer.asked_for(),
        [STANDING_RETRY],
        "the pace is one sleep, set when the look ended"
    );
}

#[tokio::test]
async fn a_rise_of_the_gate_alone_starts_no_look() {
    let rig = rig(vec![Ok(PublishState::Listed)]);
    rig.run();
    rig.waits(1).await;

    // A sign-in or a sign-out begins: only its end wakes the keeper.
    rig.account.raises_the_gate();
    the_keeper_has_every_turn_it_can_take().await;
    assert_eq!(
        rig.account.reads(),
        1,
        "the rise of the gate started a look"
    );
    assert_eq!(
        rig.timer.asked_for(),
        [STANDING_RETRY],
        "the rise of the gate moved the pace"
    );
}

#[tokio::test]
async fn nothing_is_owed_to_the_check_after_two_readings_that_differ() {
    // The first reading is unread and the second reads signed out, and the other way round.
    for (first, second) in [
        (GrantMark::unread(), GrantMark::signed_out()),
        (GrantMark::signed_out(), GrantMark::unread()),
    ] {
        let rig = signed_out_owing("owed");
        rig.account.the_mark_reads(first);
        let (mut reached, answer) = rig.account.holds_the_answer_of_the_next_read();
        rig.run();
        within("the look's read", reached.wait_for(|reached| *reached))
            .await
            .expect("the gate lives");

        // The mark reads otherwise by the time the look reads it again.
        rig.account.the_mark_reads(second);
        answer.release.notify_one();
        rig.waits(1).await;
        the_keeper_has_every_turn_it_can_take().await;

        // The mark reads signed out for the check, and the row of the ending stands.
        rig.account.the_mark_reads(GrantMark::signed_out());
        assert!(rig.keeper.row_of("owed").expect("reads").is_some());
        assert!(
            !rig.keeper
                .doctor_check(rig.timer.unix_ms())
                .detail()
                .contains("not settled"),
            "a look whose two readings differed left an ending owed to the check"
        );
    }
}

#[tokio::test]
async fn a_grant_written_with_no_signal_is_listed_at_the_pace() {
    let rig = rig_over(
        Account::holding(GrantMark::signed_out()),
        vec![Ok(PublishState::Listed)],
    );
    rig.run();
    rig.waits(1).await;
    rig.account.the_mark_reads(GrantMark::of_sign_in("one"));
    the_keeper_has_every_turn_it_can_take().await;
    assert_eq!(rig.account.reads(), 1, "a silent grant started a look");
    assert_eq!(rig.timer.asked_for(), [STANDING_RETRY]);

    rig.lets_the_wait_end(STANDING_RETRY).await;
    rig.waits(2).await;
    the_keeper_has_every_turn_it_can_take().await;
    assert_eq!(rig.account.tokens(), 1);
    assert_eq!(rig.service.publishes(), 1);
    assert_eq!(rig.row("one").last_result, Some(Confirmed::Listed));
}

#[tokio::test]
async fn what_this_computer_told_the_service_is_listed_from_its_first_request() {
    let rig = rig(vec![Ok(PublishState::Listed)]);
    assert_eq!(
        privacy_item(&rig.record).expect("reads"),
        None,
        "nothing has left before a request"
    );
    let first = rig.timer.unix_ms();
    let (mut reached, request) = rig.service.holds_the_next_request();
    rig.run();
    within("the request's wait", reached.wait_for(|reached| *reached))
        .await
        .expect("the gate lives");
    // The request has left and the service has not answered: the item stands from its first
    // moment.
    let before_the_answer = privacy_item(&rig.record)
        .expect("reads")
        .expect("a request has left");
    assert_eq!(
        before_the_answer.left_at_ms,
        kr_protocol::scalars::TimestampMs::new(first)
    );
    assert_eq!(rig.row("one").last_result, None);

    request.release.notify_one();
    rig.waits(1).await;
    rig.record
        .sending("later", "https://account.example", first + 1000)
        .expect("a row of a later sign-in");

    let item = privacy_item(&rig.record)
        .expect("reads")
        .expect("a request has left");
    assert_eq!(item.kind, "account list");
    assert_eq!(item.reference, "this computer");
    assert_eq!(
        item.left_at_ms,
        kr_protocol::scalars::TimestampMs::new(first)
    );
    assert!(!item.deletable);
}

/* ---- What `kr doctor` says of the listing --------------------------------------------------- */

/// A day, in milliseconds.
const A_DAY_MS: u64 = 86_400_000;

#[tokio::test]
async fn the_check_says_the_listing_was_accepted_today_and_then_how_many_days_ago() {
    let rig = rig(vec![Ok(PublishState::Listed)]);
    rig.run();
    rig.waits(1).await;
    let now = rig.timer.unix_ms();
    let today = rig.keeper.doctor_check(now);
    assert_eq!(today.status, DoctorStatus::Ok);
    assert_eq!(
        today.detail(),
        "Listed in your account. The service last accepted this computer's listing today."
    );
    assert_eq!(
        rig.keeper.doctor_check(now + 3 * A_DAY_MS).detail(),
        "Listed in your account. The service last accepted this computer's listing 3 days ago."
    );
}

#[tokio::test]
async fn the_check_says_what_the_service_confirmed_after_a_removal_and_after_a_full_account() {
    let removed = rig(vec![Ok(PublishState::Removed)]);
    removed.run();
    removed.waits(1).await;
    let check = removed.keeper.doctor_check(removed.timer.unix_ms());
    assert_eq!(check.status, DoctorStatus::Warning);
    assert_eq!(
        check.detail(),
        "Not listed: an app removed this computer from your account's list. Sign in again at \
         this computer to list it."
    );

    let full = rig(vec![Ok(PublishState::Full)]);
    full.run();
    let (asked, _release) = within("a timed wait", full.timer.next_wait()).await;
    assert_eq!(asked, STANDING_RETRY);
    let check = full.keeper.doctor_check(full.timer.unix_ms());
    assert_eq!(check.status, DoctorStatus::Warning);
    assert_eq!(
        check.detail(),
        "Not listed: your account lists 32 computers. Remove one in an app; this computer tries \
         again every 5 minutes."
    );
}

#[tokio::test]
async fn a_cut_request_before_any_answer_leaves_the_check_not_applicable() {
    let rig = rig(vec![Err(cut())]);
    rig.run();
    let (asked, _release) = within("a timed wait", rig.timer.next_wait()).await;
    assert_eq!(asked, STANDING_RETRY);
    let check = rig.keeper.doctor_check(rig.timer.unix_ms());
    assert_eq!(check.status, DoctorStatus::NotApplicable);
    assert_eq!(
        check.detail(),
        "This computer has no answer from the service about its listing yet."
    );
}

#[tokio::test]
async fn the_check_is_not_confirmed_after_a_cut_request_that_follows_an_answer() {
    let rig = rig(vec![Ok(PublishState::Full), Err(cut())]);
    rig.run();
    rig.lets_the_wait_end(STANDING_RETRY).await;
    rig.waits(2).await;
    assert_eq!(rig.service.publishes(), 2);
    assert_eq!(rig.keeper.observed().last, Some(Answer::Failed));
    let check = rig.keeper.doctor_check(rig.timer.unix_ms());
    assert_eq!(check.status, DoctorStatus::Warning);
    assert_eq!(
        check.detail(),
        "Not confirmed: the last request to the service failed. It tries again."
    );
}

#[tokio::test]
async fn the_check_says_the_service_asks_for_a_new_sign_in_and_never_that_it_tries_again() {
    let rig = rig(vec![Err(refused(
        ErrorCode::PermissionDenied,
        Some(SIGN_IN_REQUIRED),
    ))]);
    rig.run();
    let (asked, _release) = within("a timed wait", rig.timer.next_wait()).await;
    assert_eq!(asked, STANDING_RETRY);
    let check = rig.keeper.doctor_check(rig.timer.unix_ms());
    assert_eq!(check.status, DoctorStatus::Warning);
    assert_eq!(
        check.detail(),
        "Not confirmed: the service asks for a new sign-in. Sign in again at this computer."
    );
}

#[tokio::test]
async fn the_check_says_a_sign_in_without_the_scope_must_be_made_again() {
    let rig = rig(vec![Ok(PublishState::Listed)]);
    rig.account
        .refuses_the_next_token(refused(ErrorCode::PermissionDenied, None));
    rig.run();
    rig.waits(1).await;
    let check = rig.keeper.doctor_check(rig.timer.unix_ms());
    assert_eq!(check.status, DoctorStatus::Warning);
    assert_eq!(
        check.detail(),
        "Not listed: the sign-in does not list this computer. Sign in again."
    );
}

#[tokio::test]
async fn the_check_is_not_applicable_where_the_service_does_not_list_computers() {
    let rig = rig(vec![Ok(PublishState::Listed)]);
    rig.account
        .refuses_the_next_token(refused(ErrorCode::PermissionDenied, None));
    *rig.account
        .offers
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some(false);
    rig.run();
    rig.waits(1).await;
    assert_eq!(rig.service.publishes(), 0);
    let check = rig.keeper.doctor_check(rig.timer.unix_ms());
    assert_eq!(check.status, DoctorStatus::NotApplicable);
}

#[tokio::test]
async fn the_check_before_the_first_answer_is_not_applicable_whatever_an_earlier_sign_in_left() {
    let directory = tempfile::tempdir().expect("a directory");
    let record = Arc::new(Record::open(directory.path()).expect("a new record opens"));
    let origin = "https://account.example";
    record.sending("earlier", origin, 1000).expect("a row");
    record
        .confirmed("earlier", Confirmed::Listed, 1000)
        .expect("a result");
    // The host holds a new sign-in that has had no answer, and the keeper is not asked to run.
    let rig = rig_with(
        Account::holding(GrantMark::of_sign_in("new")),
        Vec::new(),
        directory,
        record,
    );
    assert_eq!(rig.keeper.observed(), Observed::default());
    let check = rig.keeper.doctor_check(1000);
    assert_eq!(check.status, DoctorStatus::NotApplicable);
    assert_eq!(
        check.detail(),
        "This computer has no answer from the service about its listing yet."
    );
}

#[tokio::test]
async fn a_restart_reports_what_the_record_holds_of_the_sign_in_the_host_holds() {
    let directory = tempfile::tempdir().expect("a directory");
    let record = Arc::new(Record::open(directory.path()).expect("a new record opens"));
    let origin = "https://account.example";
    record.sending("one", origin, 1000).expect("a row");
    record
        .confirmed("one", Confirmed::Listed, 1000)
        .expect("a result");
    let rig = rig_with(
        Account::holding(GrantMark::of_sign_in("one")),
        Vec::new(),
        directory,
        record,
    );
    assert_eq!(rig.keeper.observed(), Observed::default());
    let check = rig.keeper.doctor_check(1000 + 2 * A_DAY_MS);
    assert_eq!(check.status, DoctorStatus::Ok);
    assert_eq!(
        check.detail(),
        "Listed in your account. The service last accepted this computer's listing 2 days ago."
    );
}

/// A host that held a listing of the sign-in "one", asked once more and got `answer`, and was
/// started again over the same record: its keeper has seen nothing in its own run.
async fn restarted_after(answer: kr_client::Result<PublishState>) -> Rig {
    let directory = tempfile::tempdir().expect("a directory");
    let record = Arc::new(Record::open(directory.path()).expect("a new record opens"));
    let origin = "https://account.example";
    record.sending("one", origin, 1000).expect("a row");
    record
        .confirmed("one", Confirmed::Listed, 1000)
        .expect("a result");
    let before = rig_with(
        Account::holding(GrantMark::of_sign_in("one")),
        vec![answer],
        directory,
        record,
    );
    before.run();
    before.waits(1).await;
    let Rig {
        directory, keeper, ..
    } = before;
    drop(keeper);
    let record = Arc::new(Record::open(directory.path()).expect("the record opens again"));
    rig_with(
        Account::holding(GrantMark::of_sign_in("one")),
        Vec::new(),
        directory,
        record,
    )
}

#[tokio::test]
async fn a_refusal_after_a_listing_is_what_a_restart_reads() {
    let rig = restarted_after(Err(refused(
        ErrorCode::PermissionDenied,
        Some(SIGN_IN_REQUIRED),
    )))
    .await;
    assert_eq!(rig.keeper.observed(), Observed::default());
    assert_eq!(
        rig.row("one").last_result,
        Some(Confirmed::SignInRefused),
        "the service's last answer is kept"
    );
    let check = rig.keeper.doctor_check(rig.timer.unix_ms());
    assert_eq!(check.status, DoctorStatus::Warning);
    assert_eq!(
        check.detail(),
        "Not confirmed: the service asks for a new sign-in. Sign in again at this computer."
    );
}

#[tokio::test]
async fn a_cut_request_after_a_listing_leaves_a_restart_reading_the_listing() {
    let rig = restarted_after(Err(cut())).await;
    assert_eq!(rig.keeper.observed(), Observed::default());
    assert_eq!(rig.row("one").last_result, Some(Confirmed::Listed));
    let check = rig.keeper.doctor_check(1000);
    assert_eq!(check.status, DoctorStatus::Ok);
    assert_eq!(
        check.detail(),
        "Listed in your account. The service last accepted this computer's listing today."
    );
}

#[tokio::test]
async fn the_check_of_a_host_signed_out_is_not_applicable() {
    let rig = rig_over(Account::holding(GrantMark::signed_out()), Vec::new());
    let check = rig.keeper.doctor_check(rig.timer.unix_ms());
    assert_eq!(check.status, DoctorStatus::NotApplicable);
    assert_eq!(
        check.detail(),
        "This computer is not signed in, so it does not list itself."
    );
}

#[tokio::test]
async fn the_check_of_a_host_signed_out_warns_that_a_sign_out_is_not_settled_with_the_service() {
    let directory = tempfile::tempdir().expect("a directory");
    let record = Arc::new(Record::open(directory.path()).expect("a new record opens"));
    record
        .sending("owed", "https://account.example", 1000)
        .expect("a row");
    let account = Account::holding(GrantMark::signed_out());
    account.owes_an_ending_for("owed");
    let rig = rig_with(account, Vec::new(), directory, record);
    // Before its first look the keeper does not know what the host owes, and the check says
    // nothing of an ending.
    assert_eq!(
        rig.keeper.doctor_check(rig.timer.unix_ms()).detail(),
        "This computer is not signed in, so it does not list itself."
    );
    rig.run();
    rig.waits(1).await;
    let check = rig.keeper.doctor_check(rig.timer.unix_ms());
    assert_eq!(check.status, DoctorStatus::Warning);
    assert_eq!(
        check.detail(),
        "A sign-out is not settled with the service yet. Until then this computer can stay on \
         your account's list. It tries again every 5 minutes."
    );
}

#[tokio::test]
async fn an_ending_the_service_has_not_taken_is_sent_again_at_each_pace_until_it_is_taken() {
    let rig = signed_out_owing("owed");
    rig.run();
    rig.waits(1).await;
    assert_eq!(rig.account.sends(), 1, "the first look sends the ending");
    assert!(rig.keeper.row_of("owed").expect("reads").is_some());

    // The service is still out of reach: the look at the pace sends the ending again, and it stays
    // owed.
    rig.lets_the_wait_end(STANDING_RETRY).await;
    rig.waits(2).await;
    the_keeper_has_every_turn_it_can_take().await;
    assert_eq!(rig.account.sends(), 2, "the next look sends it again");
    assert!(rig.keeper.row_of("owed").expect("reads").is_some());
    assert_eq!(
        rig.keeper.doctor_check(rig.timer.unix_ms()).status,
        DoctorStatus::Warning
    );

    // The service takes the ending at the next send, and then nothing of it is owed.
    rig.account.service_is_back();
    rig.lets_the_wait_end(STANDING_RETRY).await;
    rig.waits(3).await;
    the_keeper_has_every_turn_it_can_take().await;
    assert_eq!(rig.account.sends(), 3);
    assert_eq!(rig.keeper.row_of("owed").expect("reads"), None);
    assert_eq!(
        rig.keeper.doctor_check(rig.timer.unix_ms()).status,
        DoctorStatus::NotApplicable
    );
}

#[tokio::test]
async fn the_check_says_nothing_of_an_ending_when_no_row_of_the_record_remains() {
    let account = Account::holding(GrantMark::signed_out());
    account.owes_an_ending_for("owed");
    let rig = rig_over(account, Vec::new());
    rig.run();
    rig.waits(1).await;

    // The host owes an ending, but the record holds nothing that could stay on the list.
    assert_eq!(
        rig.keeper.doctor_check(rig.timer.unix_ms()).detail(),
        "This computer is not signed in, so it does not list itself."
    );
}

#[tokio::test]
async fn the_check_says_nothing_of_an_ending_before_the_look_that_sees_the_sign_out() {
    let directory = tempfile::tempdir().expect("a directory");
    let record = Arc::new(Record::open(directory.path()).expect("a new record opens"));
    record
        .sending("owed", "https://account.example", 1000)
        .expect("a row");
    let account = Account::holding(GrantMark::of_sign_in("one"));
    account.owes_an_ending_for("owed");
    let rig = rig_with(account, vec![Ok(PublishState::Listed)], directory, record);
    rig.run();
    rig.waits(1).await;

    // The look was made while a sign-in stood, so what it read of the endings that are owed does
    // not stand for a host that is signed out now. The keeper has not looked since.
    rig.account.is_ended_by_the_service();
    assert_eq!(
        rig.keeper.doctor_check(rig.timer.unix_ms()).detail(),
        "This computer is not signed in, so it does not list itself."
    );
}

#[tokio::test]
async fn a_sign_in_that_ends_during_a_look_is_seen_by_one_more_look() {
    let directory = tempfile::tempdir().expect("a directory");
    let record = Arc::new(Record::open(directory.path()).expect("a new record opens"));
    record
        .sending("one", "https://account.example", 1000)
        .expect("a row");
    record
        .confirmed("one", Confirmed::Listed, 1000)
        .expect("a result");
    let account = Account::holding(GrantMark::of_sign_in("one"));
    let (mut reached, answer) = account.holds_the_answer_of_the_next_read();
    let rig = rig_with(account, Vec::new(), directory, record);
    rig.run();
    within("the look's read", reached.wait_for(|reached| *reached))
        .await
        .expect("the gate lives");

    // The read has found the sign-in held. It ends now, with nothing owed, before the read returns.
    rig.account.is_ended_by_the_service();
    answer.release.notify_one();
    rig.waits(1).await;
    the_keeper_has_every_turn_it_can_take().await;
    assert_eq!(
        rig.account.reads(),
        2,
        "the sign-in ended during the look, and no look followed"
    );
    assert_eq!(
        rig.account.tokens(),
        0,
        "the second reading saw the sign-out, so no try followed the look"
    );
    assert_eq!(
        rig.keeper.row_of("one").expect("reads"),
        None,
        "the row of a sign-in that is neither held nor owed an ending stands"
    );
}

#[tokio::test]
async fn the_check_says_nothing_of_an_ending_when_the_look_could_not_read_what_is_held() {
    let directory = tempfile::tempdir().expect("a directory");
    let record = Arc::new(Record::open(directory.path()).expect("a new record opens"));
    record
        .sending("owed", "https://account.example", 1000)
        .expect("a row");
    let account = Account::holding(GrantMark::signed_out());
    account.owes_an_ending_for("owed");
    account.cannot_read_the_endings();
    let rig = rig_with(account, Vec::new(), directory, record);
    rig.run();
    rig.waits(1).await;

    assert_eq!(
        rig.keeper.doctor_check(rig.timer.unix_ms()).detail(),
        "This computer is not signed in, so it does not list itself."
    );
}

#[tokio::test]
async fn a_configuration_that_names_no_account_service_leaves_the_record_to_speak() {
    let directory = tempfile::tempdir().expect("a directory");
    let record = Arc::new(Record::open(directory.path()).expect("a new record opens"));
    record
        .sending("one", "https://account.example", 1000)
        .expect("a row");
    record
        .confirmed("one", Confirmed::Listed, 1000)
        .expect("a result");
    let rig = rig_with(
        Account::holding(GrantMark::of_sign_in("one")),
        Vec::new(),
        directory,
        record,
    );
    // The managed origins were taken out of the configuration under the sign-in that is kept.
    rig.account
        .refuses_the_next_token(refused(ErrorCode::HostNotConfigured, None));
    rig.run();
    rig.waits(1).await;
    assert_eq!(rig.account.tokens(), 1);
    assert_eq!(rig.service.publishes(), 0);
    assert_eq!(rig.keeper.observed(), Observed::default());
    let check = rig.keeper.doctor_check(1000);
    assert_eq!(check.status, DoctorStatus::Ok);
    assert_eq!(
        check.detail(),
        "Listed in your account. The service last accepted this computer's listing today."
    );

    // The daemon reads its configuration when it starts and not again, so no wait mends the
    // refusal: the keeper asks for the pace and for no token at it while the sign-in stands.
    assert_eq!(rig.timer.asked_for(), [STANDING_RETRY]);
    rig.lets_the_wait_end(STANDING_RETRY).await;
    rig.waits(2).await;
    the_keeper_has_every_turn_it_can_take().await;
    assert_eq!(rig.account.tokens(), 1, "the pace asked for a token again");

    // A change of the sign-in is asked as any other: the pace moved the clock past the gap since
    // the first try, so the keeper asks for a token at the change.
    rig.account.signs_in_as("two");
    the_keeper_has_every_turn_it_can_take().await;
    assert_eq!(rig.account.tokens(), 2);
}

#[test]
fn a_mark_names_the_sign_in_it_is_of() {
    assert_eq!(GrantMark::of_sign_in("one").sign_in(), Some("one"));
    assert_eq!(GrantMark::signed_out().sign_in(), None);
}

/* ---- What leaves the computer --------------------------------------------------------------- */

/// What one request carried: its address, its body and its headers.
type Request = (String, Vec<u8>, Vec<(String, String)>);

/// A transport that keeps what a request carried and answers that the listing stands.
#[derive(Debug, Default)]
struct Wire {
    sent: Mutex<Vec<Request>>,
}

impl ServiceHttp for Wire {
    fn post_json<'a>(
        &'a self,
        url: &'a str,
        body: &'a [u8],
        headers: &'a [ServiceHeader<'a>],
    ) -> ServiceFuture<'a, ServiceHttpAnswer> {
        Box::pin(async move {
            self.sent
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((
                    url.to_owned(),
                    body.to_vec(),
                    headers
                        .iter()
                        .map(|header| (header.name.to_owned(), header.value.to_owned()))
                        .collect(),
                ));
            Ok(ServiceHttpAnswer {
                status: 200,
                body: br#"{"ok":true,"data":{"state":"listed"}}"#.to_vec(),
            })
        })
    }
}

#[tokio::test]
async fn the_request_that_leaves_the_computer_has_exactly_the_published_fields() {
    let wire = Arc::new(Wire::default());
    let origin = GatewayOrigin::new("https://account.example").expect("an origin");
    let signer = Arc::new(crate::push::sender::HostSigner::new(
        AuthorisationKeyPair::generate().expect("a key"),
    ));
    let relay = Arc::new(ManagedRelayLeaseService::new(
        origin,
        Arc::clone(&wire) as Arc<dyn ServiceHttp>,
        signer,
    ));
    let account = Arc::new(Account::holding(GrantMark::of_sign_in("one")));
    let timer = HeldTimer::held();
    let directory = tempfile::tempdir().expect("a directory");
    let keeper = Keeper::new(
        Arc::new(ManagedMachineService::new(relay)),
        "https://account.example".to_owned(),
        Arc::clone(&account) as Arc<dyn SignIn>,
        Arc::clone(&timer) as Arc<dyn Timer>,
        Arc::new(Record::open(directory.path()).expect("a new record opens")),
    );
    let endpoint = EndpointKey::from_bytes([7; 32]);
    keeper.run(endpoint);
    let mut looks = keeper.looks();
    within("the listing", looks.wait_for(|looks| *looks >= 1))
        .await
        .expect("the keeper is alive");

    let sent = wire.sent.lock().expect("the stand-in").clone();
    assert_eq!(sent.len(), 1, "one request leaves, and no other");
    let (url, body, headers) = &sent[0];
    assert!(url.ends_with("/api/machines/publish"), "{url}");
    assert_eq!(
        headers,
        &[("authorization".to_owned(), "Bearer a-token".to_owned())],
        "the account's token is the one header"
    );
    let request: serde_json::Value = serde_json::from_slice(body).expect("a JSON request");
    let members = |value: &serde_json::Value| -> Vec<String> {
        let mut names: Vec<String> = value
            .as_object()
            .expect("an object")
            .keys()
            .cloned()
            .collect();
        names.sort();
        names
    };
    assert_eq!(members(&request), ["body", "signature"]);
    assert_eq!(
        members(&request["body"]),
        ["account_id", "endpoint_id", "os"],
        "the published body names these fields and no others"
    );
    assert_eq!(request["body"]["account_id"], ACCOUNT);
    assert_eq!(
        request["body"]["endpoint_id"],
        kr_protocol::scalars::to_base64url(endpoint.as_bytes())
    );
    assert_eq!(request["body"]["os"], std::env::consts::OS);
}
