//! The listing of this computer in the person's account, kept by the host.
//!
//! A person adds a computer to an account by signing it in, and an application of the account
//! starts a session on a computer it finds in the account's list. So after a sign-in the host
//! tells the account service that it exists: its endpoint and its platform, under the account's
//! own identifier, signed with the host's key. The service is not trusted for admission. A listing
//! never lets a device reach this computer (pairing does), and nothing the host reads from the list
//! is evidence for one.
//!
//! # What leaves the computer
//!
//! One request, `publish`, which carries exactly these fields: the host's own endpoint, a word for
//! its platform (`macos`, `linux`, `windows` and the like), and the account's identifier that the
//! sign-in's token names. The service learns the host's key from the request's signature and the
//! sign-in from the token. No name, user name, path, address, relay, build or time of this host is
//! sent.
//!
//! # When it asks
//!
//! A try is made after a sign-in has finished, at the start of a daemon that is signed in, and
//! whenever the grant the host holds is another one than the last try was made under. Two tries are
//! at least [`MIN_ASK_GAP`] apart, whatever woke the keeper. What follows an answer is
//! [`next_after`]'s table: nothing until the grant changes after an answer that lists or removes
//! the computer, so no timer runs after a success and nothing beats like a heartbeat; another try
//! after [`STANDING_RETRY`] when the account is full, when the request failed or was cut, and when
//! the service says the person must sign in; another after [`MIN_ASK_GAP`] when a sign-out
//! cancelled the try; and nothing when the sign-in was not given the scope or the service does not
//! offer it.
//!
//! # What it waits for
//!
//! The keeper waits for its token and for its request with nothing around them that could end the
//! wait: no timeout and no select. A refresh of the sign-in that is dropped after the service
//! rotated the grant would leave the host holding a spent token, and the next refresh would end the
//! grant. A sign-out does not wait for the keeper either: the leaving signal of the sign-in refuses
//! a token that would start a refresh, and the keeper counts that try as no result. The keeper is
//! stopped at its waits, never inside a token or a request: dropping it ends the task the next time
//! the task looks, and a try that is under way ends first.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use kr_client::ClientError;
use kr_client::services::account::TokenOfAccount;
use kr_client::services::machines::{
    MachineService, ManagedMachineService, PublishRequest, PublishState,
};
use kr_client::services::relay::ManagedRelayLeaseService;
use kr_client::services::{HttpService, ServiceFuture, ServiceHttp, managed_response_limits};
use kr_crypto::keys::AuthorisationKeyPair;
use kr_protocol::error::ErrorCode;
use kr_protocol::scalars::EndpointKey;
use kr_protocol::service::GatewayOrigin;
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;

use crate::account::{GrantMark, HostAccount};
use crate::config::Outbound;
use crate::quiet::Timer;
use crate::relay_leases::{MIN_ASK_GAP, RELAY_DEADLINES, STANDING_RETRY};

/// The service's code for a sign-in that only the person can mend.
const SIGN_IN_REQUIRED: &str = "REAUTHENTICATION_REQUIRED";

/// What a try came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// The service lists this computer.
    Listed,
    /// The person removed this computer from the account's list, and a removed listing is not made
    /// again by this sign-in.
    Removed,
    /// The account lists as many computers as it keeps, and this one is not among them.
    Full,
    /// The request failed or was cut, so its write may or may not stand, or the token it needs
    /// could not be had for a reason that passes.
    Failed,
    /// The service says the person has to sign this computer in again.
    SignInRefused,
    /// A sign-out began and refused a token that would have started a refresh: the try has no
    /// result.
    Cancelled,
    /// The sign-in was not given the scope that lists this computer, and the service offers it.
    NoScope,
    /// The service offers no scope that lists computers, so this computer lists nothing there.
    NotOffered,
}

/// When the keeper tries again, once an answer is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    /// When the grant the host holds changes, and not before.
    OnChange,
    /// After this long, or earlier when the grant changes.
    After(Duration),
}

/// What follows each answer: the table of when the keeper asks again.
#[must_use]
pub const fn next_after(answer: Answer) -> Next {
    match answer {
        Answer::Listed | Answer::Removed | Answer::NoScope | Answer::NotOffered => Next::OnChange,
        Answer::Full | Answer::Failed | Answer::SignInRefused => Next::After(STANDING_RETRY),
        Answer::Cancelled => Next::After(MIN_ASK_GAP),
    }
}

/// What the keeper does at one look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// Make a try now.
    Try,
    /// Look again after this long, or when the grant changes; with no time, only then.
    Wait(Option<Duration>),
}

/// What to do at `now`. `triggered` says the grant the host holds is not the one the last try was
/// made under, or no try was made; `due` is when the last answer asked for another try. A try never
/// starts before [`MIN_ASK_GAP`] has passed since the last one started.
fn step(now: Instant, last_try: Option<Instant>, triggered: bool, due: Option<Instant>) -> Step {
    let Some(wanted) = (if triggered { Some(now) } else { due }) else {
        return Step::Wait(None);
    };
    let allowed = last_try
        .and_then(|started| started.checked_add(MIN_ASK_GAP))
        .unwrap_or(now);
    let at = wanted.max(allowed);
    if at <= now {
        Step::Try
    } else {
        Step::Wait(Some(at.saturating_duration_since(now)))
    }
}

/// What the keeper reads of the host's sign-in.
pub trait SignIn: Send + Sync {
    /// The grant the host holds now.
    fn mark(&self) -> GrantMark;

    /// A signal that changes whenever the account does.
    fn changes(&self) -> watch::Receiver<bool>;

    /// The token that lists this computer, with the account and the sign-in it was read under.
    fn token<'a>(&'a self, origin: &'a str) -> ServiceFuture<'a, TokenOfAccount>;

    /// Whether the account service offers the scope that lists computers.
    fn offers_publish(&self) -> ServiceFuture<'_, bool>;
}

impl SignIn for HostAccount {
    fn mark(&self) -> GrantMark {
        self.grant_mark()
    }

    fn changes(&self) -> watch::Receiver<bool> {
        Self::changes(self)
    }

    fn token<'a>(&'a self, origin: &'a str) -> ServiceFuture<'a, TokenOfAccount> {
        Box::pin(self.machine_token(origin))
    }

    fn offers_publish(&self) -> ServiceFuture<'_, bool> {
        Box::pin(self.offers_machine_publish())
    }
}

/// What the keeper has seen of its listing, which `kr doctor` says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Observed {
    /// What the latest try that came to a result came to; none before the first. A try that a
    /// sign-out cancelled has no result and leaves this as it was.
    pub last: Option<Answer>,
    /// When the service last accepted this computer's listing, in UTC milliseconds on this host's
    /// clock.
    pub accepted_at_ms: Option<u64>,
}

/// The platform word a publish names.
fn platform() -> &'static str {
    std::env::consts::OS
}

struct Shared {
    service: Arc<dyn MachineService>,
    origin: String,
    account: Arc<dyn SignIn>,
    timer: Arc<dyn Timer>,
    observed: Mutex<Observed>,
    wake: Notify,
    stopped: AtomicBool,
    running: OnceLock<()>,
    /// How many looks the keeper has finished, which a suite reads to learn that the keeper waits.
    #[cfg(any(test, feature = "testing"))]
    looks: watch::Sender<u64>,
}

impl Shared {
    fn stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    fn observed(&self) -> Observed {
        *self.observed.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Keeps what a try came to. A try that was cancelled has no result.
    fn note(&self, answer: Answer) {
        if answer == Answer::Cancelled {
            return;
        }
        let mut observed = self.observed.lock().unwrap_or_else(PoisonError::into_inner);
        observed.last = Some(answer);
        if answer == Answer::Listed {
            observed.accepted_at_ms = Some(self.timer.unix_ms());
        }
    }

    /// One try: the token, then the request. Nothing is around either, so nothing can drop a
    /// refresh half way.
    async fn try_once(&self, endpoint: EndpointKey) -> Answer {
        let answer = self.ask(endpoint).await;
        self.note(answer);
        answer
    }

    async fn ask(&self, endpoint: EndpointKey) -> Answer {
        let token = match self.account.token(&self.origin).await {
            Ok(token) => token,
            Err(error) => return self.after_no_token(&error).await,
        };
        let Ok(request) = PublishRequest::new(&token.account_id, endpoint, platform()) else {
            return Answer::Failed;
        };
        match self.service.publish(&token.token, &request).await {
            Ok(PublishState::Listed) => Answer::Listed,
            Ok(PublishState::Removed) => Answer::Removed,
            Ok(PublishState::Full) => Answer::Full,
            Err(error) if error.service_code() == Some(SIGN_IN_REQUIRED) => Answer::SignInRefused,
            Err(_) => Answer::Failed,
        }
    }

    /// What a token that could not be had comes to.
    async fn after_no_token(&self, error: &ClientError) -> Answer {
        match error.code() {
            // The leaving signal of a sign-out, or a change of the account under way.
            ErrorCode::ResourceUnavailable => Answer::Cancelled,
            // The sign-in was not given the scope: the person mends it by signing in again, unless
            // the service has no such scope to give.
            ErrorCode::PermissionDenied => match self.account.offers_publish().await {
                Ok(true) => Answer::NoScope,
                Ok(false) => Answer::NotOffered,
                Err(_) => Answer::Failed,
            },
            // No account is signed in here, or this is not the account service.
            ErrorCode::HostNotConfigured => Answer::NotOffered,
            _ => Answer::Failed,
        }
    }
}

/// The keeper of this computer's listing in the account.
pub struct Keeper {
    shared: Arc<Shared>,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl std::fmt::Debug for Keeper {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Keeper").finish_non_exhaustive()
    }
}

impl Keeper {
    /// The keeper of this host's listing at the account service the host signs in at, signing its
    /// requests with `host_key`, through the route the daemon started with. None when the host
    /// signs in nowhere, or when its route is closed: nothing is sent then, and the account says
    /// why.
    #[must_use]
    pub fn managed(
        account: &Arc<HostAccount>,
        host_key: &AuthorisationKeyPair,
        route: &Outbound,
        timer: Arc<dyn Timer>,
    ) -> Option<Self> {
        let origin = account.report().service.as_ref().map(ToString::to_string)?;
        let gateway = GatewayOrigin::new(&origin).ok()?;
        let proxy = route.proxy().ok()?;
        let http: Arc<dyn ServiceHttp> = Arc::new(
            HttpService::through(
                gateway.clone(),
                RELAY_DEADLINES,
                managed_response_limits(),
                proxy,
            )
            .ok()?,
        );
        let signer = Arc::new(crate::push::sender::HostSigner::new(host_key.clone()));
        let relay = Arc::new(ManagedRelayLeaseService::new(gateway, http, signer));
        Some(Self::new(
            Arc::new(ManagedMachineService::new(relay)),
            origin,
            Arc::clone(account) as Arc<dyn SignIn>,
            timer,
        ))
    }

    /// A keeper of the listing at `origin`, over `service`, reading the sign-in `account` holds.
    /// Nothing runs and nothing is sent until [`Self::run`].
    #[must_use]
    pub fn new(
        service: Arc<dyn MachineService>,
        origin: String,
        account: Arc<dyn SignIn>,
        timer: Arc<dyn Timer>,
    ) -> Self {
        Self {
            shared: Arc::new(Shared {
                service,
                origin,
                account,
                timer,
                observed: Mutex::new(Observed::default()),
                wake: Notify::new(),
                stopped: AtomicBool::new(false),
                running: OnceLock::new(),
                #[cfg(any(test, feature = "testing"))]
                looks: watch::channel(0).0,
            }),
            task: Mutex::new(None),
        }
    }

    /// Starts the keeper for a daemon that is on the network at `endpoint`. It does nothing the
    /// second time.
    pub fn run(&self, endpoint: EndpointKey) {
        if self.shared.running.set(()).is_err() {
            return;
        }
        let task = tokio::spawn(drive(Arc::clone(&self.shared), endpoint));
        *self.task.lock().unwrap_or_else(PoisonError::into_inner) = Some(task);
    }

    /// What the keeper has seen of its listing.
    #[must_use]
    pub fn observed(&self) -> Observed {
        self.shared.observed()
    }

    /// A count of the looks the keeper has finished, which changes each time one ends.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub fn looks(&self) -> watch::Receiver<u64> {
        self.shared.looks.subscribe()
    }
}

impl Drop for Keeper {
    /// Stops the keeper at its next wait. The task is never aborted: it may be inside a token's
    /// refresh, which a drop would leave half done.
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::SeqCst);
        self.shared.wake.notify_one();
    }
}

/// What the keeper does for as long as the daemon lives.
async fn drive(shared: Arc<Shared>, endpoint: EndpointKey) {
    let mut changes = shared.account.changes();
    // The grant the last try was made under, when it began, and when the answer asked for another.
    let mut tried: Option<GrantMark> = None;
    let mut last_try: Option<Instant> = None;
    let mut due: Option<Instant> = None;
    loop {
        if shared.stopped() {
            return;
        }
        // A change of the account after this point is seen by the wait below.
        let _ = changes.borrow_and_update();
        let now = shared.timer.now();
        let mark = shared.account.mark();
        let signed_in = mark.is_signed_in();
        if !signed_in {
            // A host that is signed out lists nothing, and its next sign-in is a new grant.
            tried = None;
            due = None;
        }
        let triggered = signed_in && tried.as_ref() != Some(&mark);
        let left = match step(now, last_try, triggered, due) {
            Step::Try => {
                tried = Some(mark);
                last_try = Some(now);
                let answer = shared.try_once(endpoint).await;
                due = match next_after(answer) {
                    Next::OnChange => None,
                    Next::After(wait) => shared.timer.now().checked_add(wait),
                };
                continue;
            }
            Step::Wait(left) => left,
        };
        #[cfg(any(test, feature = "testing"))]
        shared.looks.send_modify(|looks| *looks += 1);
        let sleeping = async {
            match left {
                Some(left) => shared.timer.sleep(left).await,
                None => std::future::pending().await,
            }
        };
        let changed = async {
            if changes.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        };
        let woken = shared.wake.notified();
        tokio::select! {
            () = sleeping => {}
            () = changed => {}
            () = woken => {}
        }
    }
}

#[cfg(test)]
mod tests;
