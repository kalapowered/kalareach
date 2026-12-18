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
//! One request, `publish`. Its body has exactly three members: the host's own endpoint, a word for
//! its platform (`macos`, `linux`, `windows` and the like), and the account's identifier that the
//! sign-in's token names. The request also carries the host's public key, a signature with its time
//! and a nonce, the sign-in's token, and the build's version in a header, and the service sees the
//! network address that the request comes from. No name, user name, path or relay of this host is
//! sent. A sign-in that was not given the scope that lists computers sends no `publish`: it sends
//! one read of the service's public metadata, with no body and no token, to learn whether the
//! service offers the scope.
//!
//! # When it asks
//!
//! A try is made after a sign-in has finished, at the start of a daemon that is signed in, and
//! whenever the sign-in the host holds is another one than the last try was made under, or has other
//! scopes. A sign-in that only gains its address or its name is the same one, and is not tried
//! again. Two tries are at least [`MIN_ASK_GAP`] apart, whatever woke the keeper. What follows an
//! answer is [`next_after`]'s table: nothing until the sign-in's standing changes after an answer
//! that lists or removes the computer, so that no listing request is made on a timer after a
//! success; another try after [`STANDING_RETRY`] when the account is full, when the request failed
//! or was cut, and when the service says the person must sign in; another after [`MIN_ASK_GAP`]
//! when a sign-out cancelled the try; and nothing when the sign-in was not given the scope, the
//! service does not offer it, or the configuration the daemon started with names no account
//! service that this host signs in at (the daemon reads it once, when it starts).
//!
//! A look sends again each ending the service has not acknowledged, reads the sign-ins the host
//! holds or owes an ending for, lets go of the rows of the others, and makes a try when one is due.
//! So an ending that did not reach the service is sent again at the keeper's pace until the service
//! takes it, and the check is a warning until then. The keeper looks at its start, after what an earlier
//! run left has been settled, so that the endings it reads are the ones the service has not taken;
//! when the standing changes (which sign-in stands, and its scopes); when the account's change
//! gate falls, which is the end of the person's own sign-in or sign-out; every
//! [`STANDING_RETRY`], in every state; and at the time that the answer of a try asks for. It
//! looks at nothing else: not at a state that is published again with the same value, and not at
//! an address or a name that arrives later for the same sign-in. A try is not followed by a look
//! of its own. So a keeper that waits sees a change of standing and the end of a sign-in or a
//! sign-out at once, and everything else, such as an ending that the service took or a store that
//! could not be read, within one [`STANDING_RETRY`] of a daemon that runs. A look or a try that is
//! under way ends first, and it has no time limit of its own. After a look whose first reading of
//! the sign-in was unread, only the end of the person's own sign-in or sign-out and the pace wake
//! the keeper. The loop's comment says the whole law and what it does not cover.
//!
//! # What it keeps
//!
//! Before each request leaves, the keeper writes it down in [`record`]: the sign-in's name, the
//! service, when the first and the latest request were about to leave, what the service last
//! confirmed and when it last accepted the listing. A request whose row could not be written is not
//! sent. The row of a sign-in goes when the host neither holds that sign-in nor owes the service
//! an ending for it, because until the service has acknowledged the ending a copy of the listing may
//! still stand there. What `kr privacy status` says of this computer's listing, and what `kr
//! doctor` says of the last confirmed result, are read from that record.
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
use kr_client::services::account::{AccountStatus, TokenOfAccount};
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
use record::{Confirmed, Record};

mod check;
pub mod record;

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
    /// The token was refused as one that this host does not hold: the host's configuration names no
    /// account service that this host signs in at (which the daemon read when it started and reads
    /// again only at its next start), or a sign-out removed the sign-in since the look began. The
    /// try has no result, and only a change of the sign-in asks again.
    NotConfigured,
    /// The token was refused as one the sign-in cannot give, and the service offers the scope that
    /// lists this computer: the sign-in was not given that scope, or it has ended. Either way the
    /// person mends it by signing in again.
    NoScope,
    /// The service offers no scope that lists computers, so this computer lists nothing there.
    NotOffered,
}

impl Answer {
    /// Whether the service itself gave this answer, as against a request that failed or a token
    /// that could not be had.
    const fn is_the_services(self) -> bool {
        matches!(
            self,
            Self::Listed | Self::Removed | Self::Full | Self::SignInRefused
        )
    }

    /// What the service confirmed, when this answer is one it gave.
    const fn confirmed(self) -> Option<Confirmed> {
        match self {
            Self::Listed => Some(Confirmed::Listed),
            Self::Removed => Some(Confirmed::Removed),
            Self::Full => Some(Confirmed::Full),
            Self::SignInRefused => Some(Confirmed::SignInRefused),
            Self::Failed
            | Self::Cancelled
            | Self::NotConfigured
            | Self::NoScope
            | Self::NotOffered => None,
        }
    }
}

/// When the keeper tries again, once an answer is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    /// When the standing of the sign-in the host holds changes (another sign-in or other scopes),
    /// and not before.
    OnChange,
    /// After this long, or earlier when that standing changes.
    After(Duration),
}

/// What follows each answer: the table of when the keeper asks again.
///
/// - A listed or removed computer, a sign-in without the scope, and a service that does not offer
///   it: nothing, until the sign-in's standing changes.
/// - A full account, a failed request, and a refusal that asks for a new sign-in: the standing
///   retry.
/// - A try that a sign-out cancelled: the least gap.
/// - A configuration that names no account service this host signs in at: nothing, until the
///   sign-in's standing changes. The daemon reads its configuration when it starts and not again while it runs, so no
///   wait mends this refusal, and a try at each gap would be refused again.
#[must_use]
pub const fn next_after(answer: Answer) -> Next {
    match answer {
        Answer::Listed
        | Answer::Removed
        | Answer::NoScope
        | Answer::NotOffered
        | Answer::NotConfigured => Next::OnChange,
        Answer::Full | Answer::Failed | Answer::SignInRefused => Next::After(STANDING_RETRY),
        Answer::Cancelled => Next::After(MIN_ASK_GAP),
    }
}

/// What the keeper does at one look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// Make a try now.
    Try,
    /// Wait this long, or with no time until the keeper's pace, and in either case no longer than
    /// the pace.
    Wait(Option<Duration>),
}

/// What to do at `now`. `triggered` says the standing of the sign-in the host holds is not the one
/// the last try was made under, or no try was made; `due` is when the last answer asked for another try. A try never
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

    /// The account's change gate: true while a change of the account (the person's own sign-in or
    /// sign-out) is under way, so that its fall is the end of one.
    fn changes(&self) -> watch::Receiver<bool>;

    /// Where the sign-in stands, which changes also when the service ends it, or a refresh narrows
    /// it, during the request of another caller.
    fn statuses(&self) -> watch::Receiver<AccountStatus>;

    /// The token that lists this computer, with the account and the sign-in it was read under.
    fn token<'a>(&'a self, origin: &'a str) -> ServiceFuture<'a, TokenOfAccount>;

    /// Whether the account service offers the scope that lists computers.
    fn offers_publish(&self) -> ServiceFuture<'_, bool>;

    /// The name of every sign-in the host holds or still owes the service an ending for.
    fn held(&self) -> ServiceFuture<'_, Vec<String>>;

    /// Sends again the ending of every sign-in the service has not acknowledged, and says how many
    /// it still has not.
    fn send_owed(&self) -> ServiceFuture<'_, usize>;
}

impl SignIn for HostAccount {
    fn mark(&self) -> GrantMark {
        self.grant_mark()
    }

    fn changes(&self) -> watch::Receiver<bool> {
        Self::changes(self)
    }

    fn statuses(&self) -> watch::Receiver<AccountStatus> {
        Self::statuses(self)
    }

    fn token<'a>(&'a self, origin: &'a str) -> ServiceFuture<'a, TokenOfAccount> {
        Box::pin(self.machine_token(origin))
    }

    fn offers_publish(&self) -> ServiceFuture<'_, bool> {
        Box::pin(self.offers_machine_publish())
    }

    fn held(&self) -> ServiceFuture<'_, Vec<String>> {
        Box::pin(self.sign_ins_held())
    }

    fn send_owed(&self) -> ServiceFuture<'_, usize> {
        Box::pin(self.send_owed_endings())
    }
}

/// What the keeper has seen of its listing in this run, which `kr doctor` says beside the record.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Observed {
    /// The name of the sign-in the latest try that came to a result was made under; none before
    /// the first. An answer says nothing of any other sign-in.
    pub sign_in: Option<String>,
    /// What that try came to; none before the first. A try that a sign-out cancelled has no result
    /// and leaves this as it was.
    pub last: Option<Answer>,
    /// Whether the service has answered a request of this run under that sign-in. A later request
    /// that failed does not undo it, and without it a failed request is no answer at all.
    pub answered: bool,
}

/// The platform word a publish names.
fn platform() -> &'static str {
    std::env::consts::OS
}

/// What `kr privacy status` lists of this computer's listing: data that left for the account's
/// list, from the moment the first request of the oldest sign-in the record still holds was about
/// to leave, and not from the first answer. It is not deletable here: the sign-out ends it. None
/// while no request has been about to leave.
///
/// # Errors
///
/// Returns an error when the record cannot be read.
pub fn privacy_item(
    record: &Record,
) -> crate::error::Result<Option<kr_protocol::privacy::PrivacyExported>> {
    Ok(record
        .first_sent_ms()?
        .map(|first| kr_protocol::privacy::PrivacyExported {
            kind: "account list".to_owned(),
            reference: "this computer".to_owned(),
            left_at_ms: kr_protocol::scalars::TimestampMs::new(first),
            deletable: false,
        }))
}

struct Shared {
    service: Arc<dyn MachineService>,
    origin: String,
    account: Arc<dyn SignIn>,
    timer: Arc<dyn Timer>,
    record: Arc<Record>,
    observed: Mutex<Observed>,
    /// The sign-ins the host owed an ending for at the keeper's last look, kept only from a look
    /// whose two readings of the mark both said that no sign-in stood: a look in which one stood at
    /// either reading, a look that could not read what is held, a look whose mark was unread at
    /// either reading, and the time before the first look leave it empty.
    owed: Mutex<Vec<String>>,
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
        self.observed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Keeps what a try made under `sign_in` came to. A try that was cancelled, or that the
    /// configuration refused, has no result.
    fn note(&self, sign_in: Option<String>, answer: Answer) {
        if matches!(answer, Answer::Cancelled | Answer::NotConfigured) {
            return;
        }
        let mut observed = self.observed.lock().unwrap_or_else(PoisonError::into_inner);
        let answered =
            answer.is_the_services() || (observed.sign_in == sign_in && observed.answered);
        *observed = Observed {
            sign_in,
            last: Some(answer),
            answered,
        };
    }

    /// One try: the token, then the request. Nothing is around either, so nothing can drop a
    /// refresh half way. `held` is the name of the sign-in the keeper held when it began. An answer
    /// is kept under the sign-in whose token carried the request, which is another one when the
    /// sign-in was replaced while the token was awaited; `held` stands for a try that had no token.
    async fn try_once(&self, endpoint: EndpointKey, held: Option<String>) -> Answer {
        let (answer, carried) = self.ask(endpoint).await;
        self.note(carried.or(held), answer);
        answer
    }

    /// The answer of one try, and the name of the sign-in of the token it was made with, when a
    /// token was had.
    async fn ask(&self, endpoint: EndpointKey) -> (Answer, Option<String>) {
        let token = match self.account.token(&self.origin).await {
            Ok(token) => token,
            Err(error) => return (self.after_no_token(&error).await, None),
        };
        let answer = self.publish_with(&token, endpoint).await;
        (answer, Some(token.generation))
    }

    async fn publish_with(&self, token: &TokenOfAccount, endpoint: EndpointKey) -> Answer {
        let Ok(request) = PublishRequest::new(&token.account_id, endpoint, platform()) else {
            return Answer::Failed;
        };
        // The row is written before the request leaves, so that what this computer told the
        // service is on the disk first. A row that could not be written means no request.
        let sign_in = token.generation.as_str();
        if self
            .record
            .sending(sign_in, &self.origin, self.timer.unix_ms())
            .is_err()
        {
            return Answer::Failed;
        }
        let answer = match self.service.publish(&token.token, &request).await {
            Ok(PublishState::Listed) => Answer::Listed,
            Ok(PublishState::Removed) => Answer::Removed,
            Ok(PublishState::Full) => Answer::Full,
            Err(error) if error.service_code() == Some(SIGN_IN_REQUIRED) => Answer::SignInRefused,
            Err(_) => Answer::Failed,
        };
        if let Some(confirmed) = answer.confirmed() {
            // A row that is not updated says what it said before this answer, and the next try
            // writes it again: the service's answer stands whether or not the host kept it.
            let _ = self
                .record
                .confirmed(sign_in, confirmed, self.timer.unix_ms());
        }
        answer
    }

    /// Sends again each ending the service has not acknowledged, then lets go of the rows of
    /// sign-ins that the host neither holds nor owes the service an ending for, and returns the
    /// name of each sign-in that it holds or owes an ending for: none when they could not be read,
    /// which lets go of nothing.
    ///
    /// The send is at each look, so an ending that failed at the start, or that a sign-out could
    /// not send, goes out again at the keeper's pace and stops when the service takes it. A send
    /// that fails changes nothing: the ending stays owed, and the look goes on.
    ///
    /// A known limit: the queue of endings keeps sixteen and drops the oldest untold one when a
    /// seventeenth comes, so the row of that sign-in goes here while the service may still hold its
    /// listing; this needs seventeen untold endings on one computer within thirty days, and the
    /// service ends such a listing with the sign-in's own end.
    async fn forget_ended(&self) -> Option<Vec<String>> {
        let _ = self.account.send_owed().await;
        let held = self.account.held().await.ok();
        if let Some(held) = &held {
            let _ = self.record.retain(held);
        }
        held
    }

    /// Keeps for the check what the host owes the service, as the last look read it.
    fn keep_owed(&self, owed: Vec<String>) {
        *self.owed.lock().unwrap_or_else(PoisonError::into_inner) = owed;
    }

    /// What a token that could not be had comes to.
    async fn after_no_token(&self, error: &ClientError) -> Answer {
        match error.code() {
            // The leaving signal of a sign-out, or a change of the account under way: the try has
            // no result, and the record of the sign-in that is held still speaks.
            ErrorCode::ResourceUnavailable => Answer::Cancelled,
            // The configuration the daemon started with names no account service that this host
            // signs in at, or a sign-out removed the sign-in: no result either, and nothing a wait
            // could mend.
            ErrorCode::HostNotConfigured => Answer::NotConfigured,
            // The sign-in was not given the scope, or it has ended: the person mends either by
            // signing in again, unless the service has no such scope to give.
            ErrorCode::PermissionDenied => match self.account.offers_publish().await {
                Ok(true) => Answer::NoScope,
                Ok(false) => Answer::NotOffered,
                Err(_) => Answer::Failed,
            },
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
    /// requests with `host_key`, through the route the daemon started with. None when the host has
    /// no account service it can use, or when its route is closed: nothing is sent then, and the
    /// account says why. A host whose document names no managed service still has a keeper, which
    /// asks nothing while no sign-in stands.
    #[must_use]
    pub fn managed(
        account: &Arc<HostAccount>,
        host_key: &AuthorisationKeyPair,
        route: &Outbound,
        timer: Arc<dyn Timer>,
        record: Arc<Record>,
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
            record,
        ))
    }

    /// A keeper of the listing at `origin`, over `service`, reading the sign-in `account` holds and
    /// keeping what it tells the service in `record`. Nothing runs and nothing is sent until
    /// [`Self::run`].
    #[must_use]
    pub fn new(
        service: Arc<dyn MachineService>,
        origin: String,
        account: Arc<dyn SignIn>,
        timer: Arc<dyn Timer>,
        record: Arc<Record>,
    ) -> Self {
        Self {
            shared: Arc::new(Shared {
                service,
                origin,
                account,
                timer,
                record,
                observed: Mutex::new(Observed::default()),
                owed: Mutex::new(Vec::new()),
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

    /// What the keeper has seen of its listing in this run.
    #[must_use]
    pub fn observed(&self) -> Observed {
        self.shared.observed()
    }

    /// What the record holds for the sign-in named `sign_in`.
    ///
    /// # Errors
    ///
    /// Returns an error when the record cannot be read.
    pub fn row_of(&self, sign_in: &str) -> crate::error::Result<Option<record::Row>> {
        self.shared.record.row_of(sign_in)
    }

    /// What `kr doctor` says of this computer's listing at `now_ms`: the last result the service
    /// confirmed for the sign-in held now, and what the host itself knows (it is not signed in, or
    /// a sign-out is not settled). Before the first answer of a sign-in it is not applicable,
    /// whatever an earlier sign-in's record holds.
    #[must_use]
    pub fn doctor_check(&self, now_ms: u64) -> kr_protocol::hostinfo::DoctorCheck {
        let mark = self.shared.account.mark();
        // A mark that cannot be read says neither that no sign-in stands nor that an ending waits.
        if mark.is_unread() {
            return check::unread_check();
        }
        let present = mark.sign_in();
        // A record that cannot be read gives no row, and the check then has no answer to report.
        let row = present.and_then(|sign_in| self.shared.record.row_of(sign_in).ok().flatten());
        // A sign-out is not settled with the service when the mark says no sign-in stands and the
        // last look that was made while no sign-in stood read an ending that the host still owes.
        // So the check speaks from the last look that ended. That look is at most one pace old,
        // unless a look or a try that is under way, which has no time limit of its own, holds the
        // next one back. A look made while a sign-in stood, a look that could not read what is held
        // or the mark, and the time before the first look leave nothing owed, and the check says
        // nothing of it. It also says nothing once no row of the record remains, since nothing then
        // stays on the account's list.
        let ending_waits = present.is_none()
            && !self
                .shared
                .owed
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_empty()
            && self.shared.record.first_sent_ms().ok().flatten().is_some();
        check::check(
            present,
            &self.shared.observed(),
            row.as_ref(),
            ending_waits,
            now_ms,
        )
    }

    /// What `kr doctor` says of a host that has no keeper: it has no account service it can use, or
    /// its route to the service is closed.
    #[must_use]
    pub fn unconfigured_check() -> kr_protocol::hostinfo::DoctorCheck {
        check::unconfigured_check()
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

/// What a listing depends on in the account: none while no sign-in stands, otherwise the name of
/// the sign-in and its scopes. The address and the name on the account are not in it.
type Standing = Option<(String, Vec<String>)>;

/// What the keeper read of the host's sign-in: none when the store could not be read, which is
/// neither a sign-out nor a sign-in, and otherwise the standing.
type Reading = Option<Standing>;

fn reading_of(mark: &GrantMark) -> Reading {
    if mark.is_unread() {
        return None;
    }
    Some(
        mark.standing()
            .map(|(sign_in, scopes)| (sign_in.to_owned(), scopes.to_vec())),
    )
}

/// Whether the sign-in changed from `before` to `now`: only where both were read.
fn changed(before: &Reading, now: &Reading) -> bool {
    matches!((before, now), (Some(before), Some(now)) if before != now)
}

/// What the keeper does for as long as the daemon lives.
///
/// The keeper LOOKS: it sends again each ending the service has not acknowledged, reads the
/// sign-ins the host holds or owes an ending for, lets go of the rows of the others, and makes a
/// try when one is due. It looks (1) at its start; (2) when the
/// standing changes, which is which sign-in stands and its scopes, seen by the account's two
/// signals and compared against the standing that was read before the look's read; (3) when the
/// account's change gate falls, which is the end of the person's own sign-in or sign-out, the only
/// changes that raise it; (4) every [`STANDING_RETRY`], in every state; and (5) at the time that
/// the answer of a try asks for. Nothing else wakes it.
///
/// - A keeper that waits sees a change of standing and the end of a sign-in or a sign-out at once;
///   a look or a try that is under way ends first. Everything else is seen within one
///   [`STANDING_RETRY`] of a daemon that runs and waits: an ending that the service took,
///   an entry that left the queue by its age or by the limit of sixteen, a write to the secret
///   store that took effect and reported a failure, a publish whose own read failed, and a store
///   that could not be read.
/// - The keeper reads the gate's latest value, so a fall that a new rise follows before it reads
///   is not seen: a gate that is up again means a change that is still open, and the fall of that
///   change wakes the keeper.
/// - The wait after a look is one sleep, set at the look's end and no longer than the standing
///   retry. A state published again with the same value, an address or a name that arrives
///   later, and a gate that rises do not move it; a timer that fires late gives one look. A try
///   is not followed by a look of its own.
/// - No listing request is made on a timer after a success: the pace only looks. It counts the
///   time that the daemon runs.
/// - A look whose read of the held sign-ins failed, or whose mark is unread at either of its two
///   reads, makes no try, changes nothing of the last try and of when its answer asked for
///   another, and leaves nothing owed to the check; its wait is exactly the standing retry. A
///   change counts only where both standings were read, so after a look whose first reading was
///   unread the account's signals show no change of standing: only the end of the person's own
///   sign-in or sign-out and the pace wake the keeper. While the start's recovery is owed each
///   look runs it once. Each look then sends the owed endings again, so an ending that the
///   service did not take goes out at this pace and at a change of standing, and no more once the
///   service has taken it; a send that fails leaves the ending owed and the look goes on.
/// - The standing is read before the look's read and once more after it. A change during the look
///   gives a try under the later standing and one more look at once, with no second try for the
///   one change; a replacement after the second read can still give one more try after the gap.
/// - Neither a look nor a try's wait for its token has a time limit of its own: a look waits for
///   the account's lock and for the start's recovery, and a try waits for its token. A try's
///   request goes through the relay's deadlines, which give the whole exchange 30 seconds.
/// - Dropping the keeper ends the wait, and the keeper then returns without a look. A look or a
///   try that is under way ends first.
async fn drive(shared: Arc<Shared>, endpoint: EndpointKey) {
    let mut changes = shared.account.changes();
    let mut states = shared.account.statuses();
    // What the last try was made under, when it began, and when the answer asked for another.
    let mut tried: Standing = None;
    let mut last_try: Option<Instant> = None;
    let mut due: Option<Instant> = None;
    loop {
        if shared.stopped() {
            return;
        }
        // A change after this point is seen by the wait below.
        let _ = changes.borrow_and_update();
        let _ = states.borrow_and_update();
        // The first reading decides the wait's comparison and what is owed.
        let before = reading_of(&shared.account.mark());
        let held = shared.forget_ended().await;
        // The look's wait may have lasted past the keeper's drop, which starts no new try.
        if shared.stopped() {
            return;
        }
        // The second reading decides the try, and what the last try and its answer left.
        let mark = shared.account.mark();
        let after = reading_of(&mark);
        let owed = match (&held, &before, &after) {
            (Some(held), Some(None), Some(None)) => held.clone(),
            _ => Vec::new(),
        };
        shared.keep_owed(owed);
        let now = shared.timer.now();
        let left = match (held.is_some(), &before, after) {
            (true, Some(_), Some(standing)) => {
                let signed_in = standing.is_some();
                if !signed_in {
                    // A host that is signed out lists nothing, and its next sign-in is a new grant.
                    tried = None;
                    due = None;
                }
                let triggered = signed_in && tried != standing;
                let left = match step(now, last_try, triggered, due) {
                    Step::Try => {
                        let sign_in = mark.sign_in().map(str::to_owned);
                        tried = standing;
                        last_try = Some(now);
                        let answer = shared.try_once(endpoint, sign_in).await;
                        due = match next_after(answer) {
                            Next::OnChange => None,
                            Next::After(wait) => shared.timer.now().checked_add(wait),
                        };
                        // No look follows the try: the keeper waits for what the answer asks for.
                        due.map(|due| due.saturating_duration_since(shared.timer.now()))
                    }
                    Step::Wait(left) => left,
                };
                left.map_or(STANDING_RETRY, |left| left.min(STANDING_RETRY))
            }
            // The held sign-ins or the mark could not be read: no try, and nothing is changed.
            _ => STANDING_RETRY,
        };
        // The one sleep of this wait is set here, at the look's end, before anything else of the
        // wait runs: what the wait reads of the account does not move it.
        let sleeping = shared.timer.sleep(left);
        #[cfg(any(test, feature = "testing"))]
        shared.looks.send_modify(|looks| *looks += 1);
        // (2) and (3): the account's signals are read, and only a change of standing or the fall
        // of the change gate ends the wait.
        let account_moved = async {
            loop {
                if changed(&before, &reading_of(&shared.account.mark())) {
                    return;
                }
                tokio::select! {
                    result = changes.changed() => {
                        if result.is_err() {
                            std::future::pending::<()>().await;
                        } else if !*changes.borrow_and_update() {
                            return;
                        }
                    }
                    result = states.changed() => {
                        if result.is_err() {
                            std::future::pending::<()>().await;
                        }
                    }
                }
            }
        };
        let woken = shared.wake.notified();
        tokio::select! {
            biased;
            () = account_moved => {}
            () = woken => {}
            () = sleeping => {}
        }
    }
}
#[cfg(test)]
mod tests;
