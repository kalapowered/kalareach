//! The keeper's cases: what follows each answer, the gap between tries, what a sign-out's refusal
//! leaves, and the one request that leaves the computer.
//!
//! The service, the sign-in and the clock are stand-ins the cases give. Every wait of a case has a
//! bound of its own, so a keeper that never gets where a case expects fails the case and does not
//! hang it.

use std::collections::VecDeque;
use std::future::Future;
use std::sync::atomic::AtomicUsize;

use kr_client::retry::UserAction;
use kr_client::services::machines::{ListingId, MachineList};
use kr_client::services::{AccountToken, ServiceHeader, ServiceHttpAnswer};
use kr_client::shown::Shown;
use kr_protocol::error::ProtocolError;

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
}

impl Service {
    fn publishes(&self) -> usize {
        self.publishes.load(Ordering::SeqCst)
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
    tokens: AtomicUsize,
    offers: Mutex<Option<bool>>,
}

impl Account {
    fn holding(mark: GrantMark) -> Self {
        Self {
            mark: Mutex::new(mark),
            changes: watch::channel(false).0,
            refusals: Mutex::default(),
            tokens: AtomicUsize::new(0),
            offers: Mutex::new(Some(true)),
        }
    }

    /// The host is signed in again, as another grant.
    fn signs_in_as(&self, generation: &str) {
        *self.mark.lock().unwrap_or_else(PoisonError::into_inner) =
            GrantMark::of_sign_in(generation);
        self.changes.send_modify(|changed| *changed = !*changed);
    }

    fn refuses_the_next_token(&self, error: ClientError) {
        self.refusals
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_back(error);
    }

    fn tokens(&self) -> usize {
        self.tokens.load(Ordering::SeqCst)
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

    fn token<'a>(&'a self, _origin: &'a str) -> ServiceFuture<'a, TokenOfAccount> {
        Box::pin(async move {
            self.tokens.fetch_add(1, Ordering::SeqCst);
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
                generation: "one".to_owned(),
            })
        })
    }

    fn offers_publish(&self) -> ServiceFuture<'_, bool> {
        Box::pin(async move {
            (*self.offers.lock().unwrap_or_else(PoisonError::into_inner)).ok_or_else(cut)
        })
    }
}

/// A keeper over the stand-ins, not yet started.
struct Rig {
    keeper: Keeper,
    service: Arc<Service>,
    account: Arc<Account>,
    timer: Arc<HeldTimer>,
}

fn rig_over(account: Account, answers: Vec<kr_client::Result<PublishState>>) -> Rig {
    let service = Arc::new(Service {
        answers: Mutex::new(answers.into()),
        publishes: AtomicUsize::new(0),
    });
    let account = Arc::new(account);
    let timer = HeldTimer::held();
    let keeper = Keeper::new(
        Arc::clone(&service) as Arc<dyn MachineService>,
        "https://account.example".to_owned(),
        Arc::clone(&account) as Arc<dyn SignIn>,
        Arc::clone(&timer) as Arc<dyn Timer>,
    );
    Rig {
        keeper,
        service,
        account,
        timer,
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
    assert!(
        rig.timer.asked_for().is_empty(),
        "no timer runs after a success: {:?}",
        rig.timer.asked_for()
    );
    let observed = rig.keeper.observed();
    assert_eq!(observed.last, Some(Answer::Listed));
    assert!(observed.accepted_at_ms.is_some());

    // The same grant is not asked for again, however long the keeper is left.
    rig.timer.advance(Duration::from_secs(3600));
    tokio::task::yield_now().await;
    assert_eq!(rig.service.publishes(), 1);
    assert!(rig.timer.asked_for().is_empty());

    // Another grant is a trigger, and the hour that passed leaves the gap behind.
    rig.account.signs_in_as("two");
    rig.waits(2).await;
    assert_eq!(rig.service.publishes(), 2);
    assert!(rig.timer.asked_for().is_empty());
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
    assert!(rig.timer.asked_for().is_empty());
    let observed = rig.keeper.observed();
    assert_eq!(observed.last, Some(Answer::Removed));
    assert_eq!(observed.accepted_at_ms, None);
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
    rig.lets_the_wait_end(STANDING_RETRY).await;
    rig.waits(2).await;
    assert_eq!(rig.service.publishes(), 2);
    let observed = rig.keeper.observed();
    assert_eq!(observed.last, Some(Answer::Listed));
    assert!(observed.accepted_at_ms.is_some());
}

#[tokio::test]
async fn a_failed_request_is_what_the_keeper_has_seen_and_accepts_nothing() {
    let rig = rig(vec![Err(refused(ErrorCode::UpstreamUnavailable, None))]);
    rig.run();
    let (asked, _release) = within("a timed wait", rig.timer.next_wait()).await;
    assert_eq!(asked, STANDING_RETRY);
    let observed = rig.keeper.observed();
    assert_eq!(observed.last, Some(Answer::Failed));
    assert_eq!(observed.accepted_at_ms, None);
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
    rig.lets_the_wait_end(MIN_ASK_GAP).await;
    rig.waits(2).await;
    assert_eq!(rig.account.tokens(), 2);
    assert_eq!(rig.service.publishes(), 1, "the cancelled try sent nothing");
    assert_eq!(rig.keeper.observed().last, Some(Answer::Listed));
}

#[tokio::test]
async fn a_cancelled_try_leaves_what_the_last_answer_was() {
    let rig = rig(vec![Ok(PublishState::Listed)]);
    rig.run();
    rig.waits(1).await;
    let accepted = rig.keeper.observed().accepted_at_ms;
    assert!(accepted.is_some());

    rig.account
        .refuses_the_next_token(refused(ErrorCode::ResourceUnavailable, None));
    rig.account.signs_in_as("two");
    // The gap passes, the try meets the refusal and is cancelled, and it asks again after a gap.
    rig.lets_the_wait_end(MIN_ASK_GAP).await;
    rig.waits(3).await;
    assert_eq!(rig.account.tokens(), 2);
    assert_eq!(rig.service.publishes(), 1, "the cancelled try sent nothing");
    let observed = rig.keeper.observed();
    assert_eq!(observed.last, Some(Answer::Listed));
    assert_eq!(observed.accepted_at_ms, accepted);
}

#[tokio::test]
async fn a_sign_in_without_the_scope_that_the_service_offers_is_not_asked_again() {
    let rig = rig(Vec::new());
    rig.account
        .refuses_the_next_token(refused(ErrorCode::PermissionDenied, None));
    rig.run();
    rig.waits(1).await;
    assert_eq!(rig.service.publishes(), 0, "no request was made");
    assert!(rig.timer.asked_for().is_empty());
    assert_eq!(rig.keeper.observed().last, Some(Answer::NoScope));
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
    assert!(rig.timer.asked_for().is_empty());
    assert_eq!(rig.keeper.observed().last, Some(Answer::NotOffered));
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
    rig.run();
    rig.waits(1).await;
    let shared = Arc::clone(&rig.keeper.shared);
    assert!(
        Arc::strong_count(&shared) >= 2,
        "the task holds the keeper's state"
    );
    drop(rig.keeper);
    within("the task's end", async {
        while Arc::strong_count(&shared) > 1 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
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
    let keeper = Keeper::new(
        Arc::new(ManagedMachineService::new(relay)),
        "https://account.example".to_owned(),
        Arc::clone(&account) as Arc<dyn SignIn>,
        Arc::clone(&timer) as Arc<dyn Timer>,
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
