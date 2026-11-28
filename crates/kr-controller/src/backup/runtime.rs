//! The carrier of this host's backup outbox: the task that takes it to the managed storage
//! service, and what `kr doctor` says of that.
//!
//! [`Uploader`] does one step at a time and says what it did. This is what runs it for as long as
//! the daemon lives. It builds the managed storage and backup manifest clients from the
//! configuration document's `storage.origin`, signs as the writer key only this host holds, and
//! presents the account token of the sign-in the host holds. It never decides what a refusal means:
//! the uploader and the service do. What it decides is when to ask again.
//!
//! # When it asks again
//!
//! * **Work arrives or becomes possible** (a generation admitted, a writer enrolled, a fence
//!   released): at once, unless the service asked to be left alone, and then when it said.
//! * **A privacy fence is raised**: at once, whatever else it waits for and whatever account token
//!   the host holds. The cleanup a fence owes ends the work in flight, and it must not wait out a
//!   delay the service asked for. A delay stays owed after a fence: it is asked for again when the
//!   fence is lifted.
//! * **The service is busy, unavailable or slow**: after the longer of the delay it named and a
//!   jittered, doubling delay of 250 ms to 30 s. A delay the service names holds every question
//!   to it, the one `kr doctor` asks and the one the host asks when it starts as well as a pass.
//! * **Only a person can clear the cause** (backup storage off, no backup allowance, a writer
//!   nobody enrolled, no usable account token): after five minutes, or when work or a writer
//!   arrives. The host's own account token is checked first and every 30 seconds, because a person
//!   signs in at a command line that tells the carrier nothing, and no request that carries the
//!   token leaves the host without a usable one. Requests that carry no token are not held back by
//!   that check: the host settles what an earlier run sent, and ends work in flight under a fence,
//!   whatever the token.
//! * **Nothing is owed**: when something changes.
//!
//! # Where it runs
//!
//! On a task of its own on the daemon's reactor, so a service that never answers holds one task and
//! stopping the daemon ends the exchange in flight. The uploader reaches the backup store only
//! through a handle that hands the thread's other tasks to another thread while it blocks, so a
//! slow disk holds one request's turn and not the reactor.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use kr_client::services::account::{AccountTokenSource, BACKUP_WRITE_SCOPE};
use kr_client::services::{
    BackupState, HttpDeadlines, HttpService, ManagedBackupManifestService, ManagedStorageService,
    Offered, ServiceClients, ServiceHttp, ServiceSigner, StorageService, StorageStatus,
    managed_response_limits,
};
use kr_crypto::keys::AuthorisationKeyPair;
use kr_crypto::sign::{SigningTranscript, sign};
use kr_protocol::error::{ErrorCode, ProtocolError};
use kr_protocol::host_account::AccountState;
use kr_protocol::hostinfo::export::Sentence;
use kr_protocol::hostinfo::{DoctorCheck, DoctorStatus};
use kr_protocol::scalars::{AuthorisationKey, KeyId, Signature64};
use kr_protocol::service::{GatewayOrigin, ServiceRequestSigner};
use kr_transport::config::ProxyUrl;
use kr_transport::reconnect::Backoff;
use tokio::task::JoinHandle;

use crate::account::HostAccount;
use crate::backup::uploader::{Hold, Idle, PassReport, Stepped, Uploader};
use crate::backup::{BackupService, BackupSignals};
use crate::error::{ControllerError, Result};
use crate::quiet::{Owed, Quiet, Timer};

/// How long a condition only a person can clear waits before the host asks again.
pub const OPERATOR_CEILING: Duration = Duration::from_secs(5 * 60);

/// How often the host looks again at the account token it holds, while there is work and no usable
/// token. A person signs in at a command line, which tells the carrier nothing.
pub const TOKEN_CHECK: Duration = Duration::from_secs(30);

/// How long a status read made for `kr doctor` may take.
pub const DOCTOR_STATUS_READ: Duration = Duration::from_secs(5);

/// How long the host waits, before it restarts, for the answer to a publication an earlier run sent
/// and never saw answered. A service that does not answer in that time is asked again by the first
/// pass, and the generation is recorded as one this host cannot establish in the meantime.
pub const SETTLE_BUDGET: Duration = Duration::from_secs(5);

/// The deadlines storage exchanges are made under.
///
/// A part is 8 MiB and the answer begins only after the whole part has been sent, so the read
/// deadline is the time the slowest uplink this host supports gets to send one: 60 seconds is about
/// 1.1 Mbit/s. The total adds the time the service takes to verify and store it.
pub const STORAGE_DEADLINES: HttpDeadlines = HttpDeadlines {
    connect: Duration::from_secs(5),
    read: Duration::from_secs(60),
    total: Duration::from_secs(90),
};

/// A key of this host's, signing a request to the service as a host's.
///
/// The writer's signs its managed-storage requests and the generations it publishes, and the
/// service reads it as a host's, which is how it treats a host-produced archive. The owner's signs
/// the enrolment of that writer.
pub(crate) struct HostKeySigner {
    pub(crate) key: AuthorisationKeyPair,
}

impl std::fmt::Debug for HostKeySigner {
    /// The public key, which is what names this writer to the service. Never the private half.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HostKeySigner")
            .field("public_key", self.key.public())
            .finish_non_exhaustive()
    }
}

impl ServiceSigner for HostKeySigner {
    fn signer(&self) -> ServiceRequestSigner {
        ServiceRequestSigner::Host
    }

    fn public_key(&self) -> AuthorisationKey {
        *self.key.public()
    }

    fn sign(&self, message: &[u8]) -> kr_client::Result<Signature64> {
        let refused = |what: String| {
            kr_client::ClientError::Host(ProtocolError::new(ErrorCode::InvalidArgument, what))
        };
        let transcript = SigningTranscript::from_canonical_bytes(
            ServiceRequestSigner::Host.domain(),
            message.to_vec(),
        )
        .map_err(|error| refused(format!("the request could not be signed: {error}")))?;
        sign(&self.key, &transcript)
            .map_err(|error| refused(format!("the request could not be signed: {error}")))
    }
}

/// What this host holds for the account token it presents, as the doctor words it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TokenState {
    /// No account is signed in.
    Absent,
    /// A sign-in is waiting for the person's browser, and nothing is signed in yet.
    SigningIn,
    /// The service ended the sign-in.
    Ended,
    /// The account is signed in and its grant lacks the scope backup storage needs, as one made
    /// before storage was selected does.
    WithoutScope,
    /// The sign-in looks whole and no token could be had from it just now, as when the account
    /// service does not answer a renewal.
    NotRenewed,
    /// The token is usable now.
    Usable,
}

impl TokenState {
    // The doctor's words for it. For a storage service the owner runs the signed-out words name
    // that service, because the managed account can be signed in while the storage account is not.
    const fn words(self, storage: bool) -> &'static str {
        match self {
            Self::Absent => {
                if storage {
                    "this host is signed in to no account at the storage service its storage.origin \
                     names"
                } else {
                    "no account is signed in on this host"
                }
            }
            Self::SigningIn => "a sign-in on this host is waiting to finish",
            Self::Ended => "the service ended the sign-in on this host",
            Self::WithoutScope => "the account signed in on this host lacks the backup.write scope",
            Self::NotRenewed => {
                "this host could not renew the token of the account signed in on this host"
            }
            Self::Usable => "an account with the backup.write scope is signed in on this host",
        }
    }

    /// What a person does about it: the sign-in is the one thing that mends each. The storage
    /// service a person runs has an account of its own, which `--storage` signs in.
    const fn remedy(self, storage: bool) -> &'static str {
        match (self, storage) {
            (Self::Absent, false) => "Sign this host in with `kr account sign-in`.",
            (Self::Absent, true) => "Sign this host in with `kr account sign-in --storage`.",
            (Self::SigningIn, false) => {
                "Finish the sign-in at the address `kr account sign-in` printed."
            }
            (Self::SigningIn, true) => {
                "Finish the sign-in at the address `kr account sign-in --storage` printed."
            }
            (Self::Ended, false) => "Sign this host in again with `kr account sign-in`.",
            (Self::Ended, true) => "Sign this host in again with `kr account sign-in --storage`.",
            (Self::WithoutScope, false) => {
                "Sign this host in again with `kr account sign-in`, which asks for backup \
                 storage because storage.origin is set."
            }
            (Self::WithoutScope, true) => {
                "Sign this host in again with `kr account sign-in --storage`, which asks for \
                 backup storage because storage.origin is set."
            }
            (Self::NotRenewed, false) => {
                "This host asks again by itself. Check that the account service is reachable, or \
                 sign this host in again with `kr account sign-in`."
            }
            (Self::NotRenewed, true) => {
                "This host asks again by itself. Check that the storage service is reachable, or \
                 sign this host in again with `kr account sign-in --storage`."
            }
            (Self::Usable, _) => "",
        }
    }
}

/// Reads the sign-in as the doctor describes it when the token source gave no token, without
/// sending anything.
///
/// Whether a request may carry the token is decided by asking the [`AccountTokenSource`], which is
/// what the clients ask. This only says why, and it is read for no other purpose.
pub(crate) fn describe_token(account: &HostAccount) -> TokenState {
    match account.report().state {
        AccountState::SignedIn { scopes, .. } => {
            if scopes.iter().any(|scope| scope == BACKUP_WRITE_SCOPE) {
                TokenState::NotRenewed
            } else {
                TokenState::WithoutScope
            }
        }
        AccountState::Ended => TokenState::Ended,
        AccountState::WaitingForBrowser { .. } | AccountState::Finishing => TokenState::SigningIn,
        AccountState::SignedOut => TokenState::Absent,
    }
}

/// What the carrier knows of the service, for `kr doctor`.
///
/// Three facts that are kept apart because each is cleared by something different: what the
/// service said about backup storage, whether the last question to it was turned back, and what
/// held back the work of the last pass. A status that reads well does not answer a publication that
/// was refused, and a pass that moved nothing does not answer a question that was.
#[derive(Debug, Default)]
struct Observed {
    /// The last answer the service gave to a status read.
    status: Option<StorageStatus>,
    /// Why the last status read was turned back by the service, when it was.
    status_refusal: Option<Hold>,
    /// What held back the work of the last pass, when something did.
    pass_hold: Option<Hold>,
    /// Whether the last question `kr doctor` put to the service went unanswered in the time it
    /// has, which leaves the last answer in hand and not known to be current.
    status_unanswered: bool,
    /// What the last pass did.
    last_pass: Option<LastPass>,
    /// Whether the carrier found work and no usable account token the last time it looked.
    token_blocked: bool,
    /// Whether the ciphertext of finished generations could not all be removed from the disk the
    /// last time the carrier tried.
    release_pending: bool,
}

impl Observed {
    /// Notes what a pass met: the answer to its status question, the refusal of the question it
    /// was turned back at, and what held its work back.
    fn note_pass(&mut self, report: &PassReport, account_moved: bool, token_refused: bool) {
        let by_login = report.hold.filter(Hold::waits_for_restart);
        if let Some(status) = &report.status {
            self.status = Some(status.clone());
            self.status_refusal = None;
            self.status_unanswered = false;
        }
        if matches!(report.idle, Some(Idle::Unavailable { .. })) && !account_moved {
            self.status_refusal = report.hold;
            self.status_unanswered = false;
        }
        // What the pass met while it carried work is what held the work back. When it met
        // nothing, that stands cleared only if the pass ran its work to the end: one that
        // stopped at a delay did not, and says nothing of what held the work before. A pass
        // that was turned back at its first question carried no work, and what it met is the
        // status refusal above.
        if let Some(login) = by_login.filter(|_| account_moved) {
            // The proxy's login is the host's and not an account's: it stopped every request
            // of the pass, whichever account it was asked for, so the account's change does
            // not clear it.
            self.pass_hold = Some(login);
        } else if account_moved {
            // Only the service names a delay, so a delay the pass was given or stopped at
            // stands whichever account it was asked for. A pass that stopped at a delay with
            // no hold of its own says nothing of what held the work before. What else the
            // pass met may have been the token of the account before the change or of the
            // one after.
            self.pass_hold = match (report.hold.and_then(|hold| hold.retry_after), report.quiet) {
                (Some(retry_after), _) => Some(Hold {
                    code: ErrorCode::ServiceCapacity,
                    retry_after: Some(retry_after),
                    offered: report.hold.map(|hold| hold.offered).unwrap_or_default(),
                    login: None,
                }),
                (None, Some(owed)) if report.hold.is_some() => Some(Hold {
                    code: ErrorCode::ServiceCapacity,
                    retry_after: Some(owed.left),
                    offered: report.hold.map(|hold| hold.offered).unwrap_or_default(),
                    login: None,
                }),
                (None, Some(_)) => self.pass_hold,
                (None, None) => None,
            };
        } else if token_refused {
            self.pass_hold = None;
            self.token_blocked = true;
        } else if report.idle.is_none() && (report.hold.is_some() || report.quiet.is_none()) {
            self.pass_hold = report.hold;
        }
        self.last_pass = Some(LastPass {
            steps: report.steps.len() as u64,
            idle: match &report.idle {
                None => None,
                Some(Idle::Unready { .. }) => Some("this host has not reconciled its backup store"),
                Some(Idle::BackupOff) => Some("backup storage is off for the account"),
                Some(Idle::Unavailable { .. }) => Some("the service could not be asked"),
            },
        });
    }

    /// Whether a hold the carrier remembers lasts until the host restarts. The hold of the last
    /// pass's work and the refusal of the last status question are kept apart, and either may be
    /// the one that the proxy's login stopped: an ordinary hold of one does not hide the stop of
    /// the other.
    fn waits_for_restart(&self) -> bool {
        [self.pass_hold, self.status_refusal]
            .into_iter()
            .flatten()
            .any(|hold| hold.waits_for_restart())
    }
}

/// Whether a pass met a refusal only a person can mend, and the host's token has stopped being
/// usable, so that the token is what to wait for. A hold that the proxy's login stopped lasts until
/// the host restarts, and no look at the token mends it, so it sets no check.
fn token_is_what_refused(hold: Option<Hold>, token_usable: bool, account_moved: bool) -> bool {
    hold.is_some_and(|hold| hold.needs_a_person() && !hold.waits_for_restart())
        && !token_usable
        && !account_moved
}

/// What one pass did, in the words `kr doctor` uses.
#[derive(Clone, Copy, Debug)]
struct LastPass {
    steps: u64,
    idle: Option<&'static str>,
}

/// What the carrier waits on next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wait {
    /// Until work arrives or a fence is raised.
    Signals,
    /// For `duration`, or until a fence is raised, or, when `wakeable`, until work arrives.
    Timed { duration: Duration, wakeable: bool },
    /// For `duration`, which is at least what is left of the delay the service asked for, or until a
    /// fence is raised, which leaves it owed. What ends the wait clears the delay `until` names and
    /// no other.
    Owed { until: Instant, duration: Duration },
}

/// The transport every request to the storage service goes through: the endpoint's own proxy and
/// the deadlines storage exchanges get.
///
/// # Errors
///
/// Returns [`ControllerError::NotConfigured`] when the transport cannot be built, which is a fault
/// in this machine's TLS configuration rather than in the service.
pub fn managed_transport(
    origin: &GatewayOrigin,
    proxy: Option<&ProxyUrl>,
) -> Result<Arc<dyn ServiceHttp>> {
    Ok(Arc::new(
        HttpService::through(
            origin.clone(),
            STORAGE_DEADLINES,
            managed_response_limits(),
            proxy,
        )
        .map_err(|error| {
            ControllerError::NotConfigured(format!(
                "{} in this host's configuration document ({}) names a service no transport \
                 reaches: {error}",
                kr_protocol::hostinfo::configuration::STORAGE_ORIGIN.key,
                kr_protocol::hostinfo::configuration::FILE_NAME,
            ))
        })?,
    ))
}

/// The clients a host with a storage service builds, and the key it signs them with.
///
/// # Errors
///
/// Returns [`ControllerError::NotConfigured`] when the transport cannot be built, which is a fault
/// in this machine's TLS configuration rather than in the service.
pub fn managed_clients(
    origin: &GatewayOrigin,
    proxy: Option<&ProxyUrl>,
    writer: &AuthorisationKeyPair,
    tokens: &Arc<dyn AccountTokenSource>,
) -> Result<ServiceClients> {
    clients_over(origin, managed_transport(origin, proxy)?, writer, tokens)
}

/// The same clients over a transport the caller made.
///
/// # Errors
///
/// Returns an error when a client cannot be built, which none is at present.
pub(crate) fn clients_over(
    origin: &GatewayOrigin,
    http: Arc<dyn ServiceHttp>,
    writer: &AuthorisationKeyPair,
    tokens: &Arc<dyn AccountTokenSource>,
) -> Result<ServiceClients> {
    let signer: Arc<dyn ServiceSigner> = Arc::new(HostKeySigner {
        key: writer.clone(),
    });
    let source = Arc::clone(tokens);
    Ok(ServiceClients {
        storage: Some(Arc::new(
            ManagedStorageService::new(origin.clone(), Arc::clone(&http), Arc::clone(&signer))
                .presenting(Arc::clone(&source))
                .leaving_delays_to_the_caller(),
        )),
        backup_manifest: Some(Arc::new(
            ManagedBackupManifestService::new(origin.clone(), http, signer)
                .presenting(source)
                .leaving_delays_to_the_caller(),
        )),
        ..ServiceClients::none()
    })
}

/// What the carrier shares with the daemon.
struct Shared {
    /// Where the carrier asks `kr doctor`'s own status question, apart from the uploader's.
    storage: Arc<dyn StorageService>,
    /// What decides whether a request may carry an account: the same source the clients ask.
    account: Arc<dyn AccountTokenSource>,
    /// The host's sign-in, read only to say what is wrong with it.
    sign_in: Arc<HostAccount>,
    /// The account the backups belong to, once the owner's setup is committed.
    binding: Arc<crate::backup::binding::Binding>,
    /// The service the host reaches, as the account mark is made for it.
    origin: String,
    writer_key_id: KeyId,
    signals: Arc<BackupSignals>,
    observed: Mutex<Observed>,
    /// When the service said it may be asked again, if it asked for a delay that has not passed.
    /// Every question to the service waits for it, whoever asks, except the ones a fence owes. The
    /// uploader holds the same record and stops between requests when it is owed.
    quiet: Arc<Quiet>,
    /// How many passes have finished, for whatever waits on one.
    passes: tokio::sync::watch::Sender<u64>,
    /// How many passes have begun. The pass numbered `n` is the one that began when this reached
    /// `n` and ended when `passes` did.
    begun: tokio::sync::watch::Sender<u64>,
    /// Whether the carrier waits with nothing standing. For this host's own tests.
    #[cfg(feature = "testing")]
    settled: tokio::sync::watch::Sender<bool>,
}

impl Shared {
    fn observed(&self) -> std::sync::MutexGuard<'_, Observed> {
        self.observed.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the account signed in now is not the one the backups belong to.
    fn signed_in_as_another(&self) -> bool {
        let Some(bound) = self.binding.read().mark else {
            return false;
        };
        self.sign_in
            .mark_at(&self.origin)
            .is_some_and(|signed_in| signed_in != bound)
    }

    /// Whether a request may carry the host's account token now.
    async fn token_usable(&self) -> bool {
        self.account.token(BACKUP_WRITE_SCOPE).await.is_ok()
    }

    /// What to wait on after the service held work back. Any delay it named was recorded where
    /// the answer arrived.
    fn after(&self, hold: Hold, backoff: &mut Backoff) -> Wait {
        if hold.waits_for_restart() {
            // The proxy's login stopped the request before it was sent, and no wait mends that: the
            // carrier waits for work, a fence or a person, and sets no timer.
            return Wait::Signals;
        }
        let owed = self.quiet.owed();
        if hold.needs_a_person() {
            // Waiting does not clear the cause, so the host asks again after five minutes or when
            // work or a writer arrives, and after a longer delay the service named. Work that
            // arrives sooner still waits out the delay: the next pass begins by looking at it.
            return Wait::Timed {
                duration: owed.map_or(OPERATOR_CEILING, |owed| OPERATOR_CEILING.max(owed.left)),
                wakeable: true,
            };
        }
        match owed {
            Some(Owed { until, left }) => Wait::Owed {
                until,
                duration: backoff.next_delay().max(left),
            },
            None => Wait::Timed {
                duration: backoff.next_delay(),
                wakeable: false,
            },
        }
    }

    /// Notes what a pass found, and says what to wait on.
    ///
    /// `account_moved` says the account changed while the pass ran: the pass's answers from the
    /// service are noted, and so is a delay the service named, but what else held its work back
    /// is not, because it may have been the token of the account before the change or of the one
    /// after. The carrier looks again soon. `token_refused` says that what held the work back was the host's own token and not a
    /// thing at the service, so the doctor says the token and not a refusal.
    fn absorb(
        &self,
        report: &PassReport,
        account_moved: bool,
        token_refused: bool,
        backoff: &mut Backoff,
    ) -> Wait {
        let progressed = report
            .steps
            .iter()
            .any(|step| !matches!(step, Stepped::Waiting { .. }));
        let waited = report
            .steps
            .iter()
            .any(|step| matches!(step, Stepped::Waiting { .. }));
        let by_login = report.hold.filter(Hold::waits_for_restart);
        self.observed()
            .note_pass(report, account_moved, token_refused);
        if progressed && report.hold.is_none() {
            backoff.reset();
        }
        if let Some(login) = by_login {
            // Held before the account is looked at: no wait, and no account, changes what stopped
            // the request.
            return self.after(login, backoff);
        }
        if account_moved {
            return Wait::Timed {
                duration: TOKEN_CHECK,
                wakeable: true,
            };
        }
        if let Some(hold) = report.hold {
            return self.after(hold, backoff);
        }
        // The pass stopped because the service asked to be left alone, in an answer to some
        // question, and work remains. It waits for the delay as it stood when the pass stopped.
        if let Some(Owed { until, left }) = report.quiet {
            return Wait::Owed {
                until,
                duration: left,
            };
        }
        match report.idle {
            Some(Idle::BackupOff) => Wait::Timed {
                duration: OPERATOR_CEILING,
                wakeable: true,
            },
            Some(Idle::Unready { .. } | Idle::Unavailable { .. }) => Wait::Timed {
                duration: backoff.next_delay(),
                wakeable: true,
            },
            None if waited => Wait::Timed {
                duration: backoff.next_delay(),
                wakeable: true,
            },
            None => Wait::Signals,
        }
    }

    async fn wait(&self, wait: Wait, timer: &dyn Timer) {
        let signals = &self.signals;
        // Only a wait that takes all three signals can tell that none of them holds a permit.
        #[cfg(feature = "testing")]
        let takes_every_signal = matches!(wait, Wait::Signals | Wait::Timed { wakeable: true, .. });
        let ended = async {
            match wait {
                Wait::Signals => {
                    tokio::select! {
                        () = signals.work.notified() => {}
                        () = signals.fence.notified() => {}
                        () = signals.person.notified() => {}
                    }
                }
                Wait::Timed {
                    duration,
                    wakeable: true,
                } => {
                    tokio::select! {
                        () = timer.sleep(duration) => {}
                        () = signals.work.notified() => {}
                        () = signals.fence.notified() => {}
                        () = signals.person.notified() => {}
                    }
                }
                Wait::Timed {
                    duration,
                    wakeable: false,
                } => {
                    tokio::select! {
                        () = timer.sleep(duration) => {}
                        () = signals.fence.notified() => {}
                        () = signals.person.notified() => {}
                    }
                }
                Wait::Owed { until, duration } => {
                    tokio::select! {
                        // What was asked for has passed, unless the service asked for more while
                        // this waited.
                        () = timer.sleep(duration) => self.quiet.passed(until),
                        () = signals.fence.notified() => {}
                    }
                }
            }
        };
        #[cfg(feature = "testing")]
        Self::say_when_nothing_stands(&self.settled, takes_every_signal, ended).await;
        #[cfg(not(feature = "testing"))]
        ended.await;
    }

    /// Runs `ended`, the wait, and raises `settled` while it waits with nothing standing.
    ///
    /// A signal that holds a permit ends the wait the first time the wait asks it, and takes the
    /// permit. So a wait that takes all three signals, and is still pending after a poll that asked
    /// each of them, found none of them holding a permit, and each now waits for the next. The
    /// carrier is then between passes, so no pass is in hand either.
    ///
    /// A poll that begins with the task's budget spent is not such a poll: the `select!` returns
    /// `Pending` before it asks any signal, and a permit stays where it is until the poll that
    /// follows. A poll that begins with budget asks every signal, and a branch that is not ready
    /// gives back the unit it took.
    ///
    /// A timer can still end such a wait without a signal. The flag is lowered when the wait ends,
    /// before the pass it starts begins. It says what the carrier found when it last asked: a
    /// signal sent after that ends the state, and the flag follows when the carrier next runs.
    #[cfg(feature = "testing")]
    async fn say_when_nothing_stands(
        settled: &tokio::sync::watch::Sender<bool>,
        takes_every_signal: bool,
        ended: impl std::future::Future<Output = ()>,
    ) {
        let mut ended = std::pin::pin!(ended);
        std::future::poll_fn(|context| {
            // Read before the poll, because the `select!` in `ended` reads the same budget first.
            let asks_every_signal = tokio::task::coop::has_budget_remaining();
            let poll = ended.as_mut().poll(context);
            if poll.is_pending() && takes_every_signal && asks_every_signal {
                settled.send_replace(true);
            }
            poll
        })
        .await;
        settled.send_replace(false);
    }

    /// One iteration: the ciphertext of finished generations is released first, whatever the
    /// service or the account is doing, and then the outbox is carried.
    ///
    /// Releasing is the host's own work on its own disk. It is not behind the token gate or the
    /// status read, so a host that is signed out, or whose service is down, still gives its disk
    /// back. When some could not be released the carrier does not go to sleep on a signal that
    /// nothing is waiting to send: it looks again after a delay, because a failed unlink is
    /// mended by time and not by anyone's action.
    async fn carry(
        &self,
        uploader: &mut Uploader,
        backup: &BackupService,
        backoff: &mut Backoff,
    ) -> Wait {
        let wait = {
            let released = on_disk(|| backup.release_finished_ciphertext());
            self.note_release(&released);
            let wait = self.carry_outbox(uploader, backup, backoff).await;
            // The pass may have finished a generation, and its ciphertext is given back now and not
            // in an iteration of its own.
            let released = on_disk(|| backup.release_finished_ciphertext());
            self.note_release(&released);
            wait
        };
        let local_work = on_disk(|| backup.has_finished_ciphertext().unwrap_or(true));
        if wait == Wait::Signals && local_work {
            return Wait::Timed {
                duration: backoff.next_delay(),
                wakeable: true,
            };
        }
        wait
    }

    fn note_release(&self, released: &Result<crate::backup::Released>) {
        self.observed().release_pending = match released {
            Ok(released) => released.pending > 0,
            Err(_) => true,
        };
    }

    /// The outbox, carried for one pass, or the reason none was made.
    async fn carry_outbox(
        &self,
        uploader: &mut Uploader,
        backup: &BackupService,
        backoff: &mut Backoff,
    ) -> Wait {
        let fenced = on_disk(|| {
            backup
                .privacy_status()
                .is_ok_and(|privacy| privacy.inhibited_at().is_some())
        });
        // A fence is answered whatever the service asked and whatever token the host holds: ending
        // work in flight is what the host owes, and a request that cannot be signed in is not sent.
        if !fenced {
            if self.observed().waits_for_restart() {
                // The proxy's login stopped the last pass's request before it was sent, and it
                // stops every other until the host restarts: no pass is made, so a release that
                // is still pending is looked at again on its own timer and nothing else is tried.
                return Wait::Signals;
            }
            if let Some(Owed { until, left }) = self.quiet.owed() {
                return Wait::Owed {
                    until,
                    duration: left,
                };
            }
            if !self.token_usable().await {
                // The question `Uploader::pass` asks before it asks the service anything.
                let nothing_to_carry = !uploader.has_work().unwrap_or(true);
                // Nothing that carries the token leaves this host without a usable one. With
                // nothing to carry there is nothing to check for either, and work arriving is
                // what looks again.
                self.observed().token_blocked = !nothing_to_carry;
                return if nothing_to_carry {
                    Wait::Signals
                } else {
                    Wait::Timed {
                        duration: TOKEN_CHECK,
                        wakeable: true,
                    }
                };
            }
        }
        self.observed().token_blocked = false;
        let grant = self.sign_in.grant_mark();
        match uploader.pass(kr_ipc::now_ms()).await {
            Ok(report) => {
                // A refusal only a person can mend, met by a host whose token has stopped being
                // usable, is the token to wait for and not a five-minute wait. Whether the token
                // is usable is asked once the pass is over and before the account is looked at
                // again, so that "the account is as it was when the pass began" vouches for the
                // answer: a person who signs in, out or again while a pass runs changes the token
                // the pass's requests present from one request to the next, and then nothing the
                // pass met says anything sure of the service or of the token.
                let by_a_person = report.hold.is_some_and(|hold| hold.needs_a_person());
                let usable = !by_a_person || self.token_usable().await;
                let account_moved = self.sign_in.grant_mark() != grant;
                let token_refused = token_is_what_refused(report.hold, usable, account_moved);
                let wait = self.absorb(&report, account_moved, token_refused, backoff);
                // Under a fence the wait the fence asked for stands.
                if token_refused && !fenced {
                    return Wait::Timed {
                        duration: TOKEN_CHECK,
                        wakeable: true,
                    };
                }
                wait
            }
            Err(error) => {
                eprintln!("kr-controller: the backup pass could not use its store: {error}");
                Wait::Timed {
                    duration: backoff.next_delay(),
                    wakeable: true,
                }
            }
        }
    }

    /// Asks the service what it says about backup storage and notes the answer. A refusal is
    /// returned, and any delay in it is owed to every question that follows.
    async fn read_status(&self) -> Option<Hold> {
        match self.storage.status().await {
            Ok(status) => {
                let mut observed = self.observed();
                observed.status = Some(status);
                observed.status_refusal = None;
                observed.status_unanswered = false;
                None
            }
            Err(error) => {
                let hold = Hold::of(&error);
                {
                    let mut observed = self.observed();
                    observed.status_refusal = Some(hold);
                    observed.status_unanswered = false;
                }
                if let Some(delay) = hold.retry_after {
                    self.quiet.owe(delay);
                }
                Some(hold)
            }
        }
    }
}

/// Runs `access`, which blocks on the disk, without holding a thread the reactor runs other tasks
/// on.
fn on_disk<T>(access: impl FnOnce() -> T) -> T {
    tokio::task::block_in_place(access)
}

/// The carrier of one host's backup outbox.
pub struct BackupRuntime {
    shared: Arc<Shared>,
    backup: Arc<BackupService>,
    timer: Arc<dyn Timer>,
    writer_public: AuthorisationKey,
    /// The uploader, until the task takes it.
    uploader: Mutex<Option<Uploader>>,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl std::fmt::Debug for BackupRuntime {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BackupRuntime")
            .field("writer_public_key", &self.writer_public)
            .finish_non_exhaustive()
    }
}

impl BackupRuntime {
    /// Builds the carrier of `backup`'s outbox over the storage and manifest clients `clients`
    /// holds, publishing as `writer`.
    ///
    /// Nothing runs and nothing is sent until [`Self::run`].
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::NotConfigured`] when `clients` holds no storage client or no
    /// backup manifest client.
    pub fn new(
        backup: Arc<BackupService>,
        clients: &ServiceClients,
        writer: AuthorisationKeyPair,
        origin: &GatewayOrigin,
        account: Arc<HostAccount>,
        timer: Arc<dyn Timer>,
    ) -> Result<Self> {
        let (Some(storage), Some(manifest)) = (&clients.storage, &clients.backup_manifest) else {
            return Err(ControllerError::NotConfigured(
                "backup needs a storage client and a backup manifest client".to_owned(),
            ));
        };
        let writer_public = *writer.public();
        let quiet = Arc::new(Quiet::new(Arc::clone(&timer)));
        let shared = Arc::new(Shared {
            storage: Arc::clone(storage),
            account: account.bound_tokens_for(origin.as_str(), backup.binding()),
            sign_in: account,
            binding: backup.binding(),
            origin: origin.as_str().to_owned(),
            writer_key_id: writer.key_id(),
            signals: backup.signals(),
            observed: Mutex::default(),
            quiet: Arc::clone(&quiet),
            passes: tokio::sync::watch::channel(0).0,
            begun: tokio::sync::watch::channel(0).0,
            #[cfg(feature = "testing")]
            settled: tokio::sync::watch::channel(false).0,
        });
        let uploader = Uploader::new(
            Arc::clone(&backup),
            Arc::clone(storage),
            Arc::clone(manifest),
            writer,
            quiet,
            kr_ipc::now_ms(),
        );
        Ok(Self {
            shared,
            backup,
            timer,
            writer_public,
            uploader: Mutex::new(Some(uploader)),
            task: Mutex::new(None),
        })
    }

    /// What the service asked to be left alone for, which a restore's reads honour as the carrier
    /// does.
    #[must_use]
    pub fn quiet(&self) -> Arc<Quiet> {
        Arc::clone(&self.shared.quiet)
    }

    /// The public half of the key this host publishes as, which an owner enrols at the service as
    /// the writer of a collection.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub const fn writer_public_key(&self) -> AuthorisationKey {
        self.writer_public
    }

    /// Records the publications an earlier run sent that the service holds, giving the service
    /// `budget` to say, before the store is reconciled.
    ///
    /// A fetch carries no account token, so this does not wait for one. A service that does not
    /// say in time is left for the first pass, and reconciliation records the publication as one
    /// this host cannot establish in the meantime.
    pub async fn settle(&self, budget: Duration) {
        let taken = self
            .uploader
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let Some(mut uploader) = taken else {
            return;
        };
        let now = kr_ipc::now_ms();
        match tokio::time::timeout(budget, uploader.settle(now)).await {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => {
                eprintln!(
                    "kr-controller: backup could not settle what an earlier run sent: {error}"
                );
            }
            Err(_) => eprintln!(
                "kr-controller: the storage service did not say what became of an earlier \
                 publication in time, so reconciliation records it as one this host cannot \
                 establish"
            ),
        }
        *self.uploader.lock().unwrap_or_else(PoisonError::into_inner) = Some(uploader);
    }

    /// Starts carrying the outbox. It does nothing the second time.
    pub fn run(&self) {
        let Some(uploader) = self
            .uploader
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        else {
            return;
        };
        let task = tokio::spawn(drive(
            uploader,
            Arc::clone(&self.shared),
            Arc::clone(&self.backup),
            Arc::clone(&self.timer),
        ));
        *self.task.lock().unwrap_or_else(PoisonError::into_inner) = Some(task);
    }

    /// A count of the passes the carrier has finished, which changes each time one ends, so that
    /// whatever waits for the carrier to have seen something waits for that and not for a time.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub fn passes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.shared.passes.subscribe()
    }

    /// Whether the carrier waits with nothing standing: it asked each of its three signals, none
    /// held a permit, and no pass is in hand. Only the next signal, or a timer, then starts a pass.
    /// It changes to `true` when the carrier finds that, and back to `false` when its wait ends. It
    /// stays `true` if the carrier is ended during such a wait. For this host's own tests.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn waits_with_nothing_standing(&self) -> tokio::sync::watch::Receiver<bool> {
        self.shared.settled.subscribe()
    }

    /// Tells the carrier to look again now.
    pub fn wake(&self) {
        self.shared.signals.work.notify_one();
    }

    /// Tells the carrier to look again now, whatever it is waiting for but a delay the service
    /// asked for, and returns when the first pass that begins after this call has ended. What was
    /// written down before the call is what that pass reads, so whatever the call is made for has
    /// been tried once when it returns. A carrier held by a delay the service asked for begins its
    /// next pass when the delay has passed, and this waits for it.
    pub async fn carry_now(&self) {
        let first = *self.shared.begun.borrow() + 1;
        self.shared.signals.person.notify_one();
        let mut ended = self.shared.passes.subscribe();
        // The sender goes with the runtime, and a runtime that is gone carries nothing.
        let _ = ended.wait_for(|ended| *ended >= first).await;
    }

    /// What `kr doctor` says of the storage service.
    ///
    /// It asks the service about backup storage, once and for a few seconds, unless the service
    /// asked to be left alone or the host has no usable token, in which case nothing is sent and
    /// the last answer stands. Asking whether there is a usable token can renew it at the account
    /// service, under that service's own deadlines and not the status read's: a renewal is not cut
    /// off sooner than those deadlines, because the service may already have spent the refresh
    /// token it was sent.
    pub async fn doctor_check(&self) -> DoctorCheck {
        let usable = self.shared.token_usable().await;
        if usable && self.shared.quiet.left().is_none() {
            if tokio::time::timeout(DOCTOR_STATUS_READ, self.shared.read_status())
                .await
                .is_err()
            {
                self.shared.observed().status_unanswered = true;
            }
            // A token that has become usable since the carrier looked and found none is a reason
            // to look again.
            if self.shared.observed().token_blocked {
                self.wake();
            }
        }
        // A storage service the person runs has an account of its own, which the advice names.
        let storage = self.shared.sign_in.is_storage();
        let other_account = !usable && self.shared.signed_in_as_another();
        let state = if usable {
            TokenState::Usable
        } else {
            describe_token(&self.shared.sign_in)
        };
        let observed = self.shared.observed();
        let writer = self.shared.writer_key_id;

        let mut detail = Sentence::new()
            .stated(if other_account {
                "this host is signed in as another account than the one its backups belong to"
            } else {
                state.words(storage)
            })
            .stated("; ");
        detail = match (&observed.status, observed.status_refusal) {
            (Some(status), _) if status.backup == BackupState::On => {
                let detail = detail.stated("backup storage is on for the account");
                match status.allowance_bytes {
                    Some(bytes) => detail
                        .stated(", which has an allowance of ")
                        .number(bytes)
                        .stated(" bytes"),
                    None => detail,
                }
            }
            (Some(_), _) => detail.stated("backup storage is off for the account"),
            (None, Some(hold)) => hold_sentence(detail, hold, writer),
            (None, None) if self.shared.quiet.left().is_some() => {
                detail.stated("the service asked to be left alone, and the host is waiting it out")
            }
            (None, None) => detail.stated("the service has not been asked yet"),
        };
        if let Some(pass) = observed.last_pass {
            detail = detail
                .stated("; the last pass took ")
                .number(pass.steps)
                .stated(" steps");
            if let Some(idle) = pass.idle {
                detail = detail.stated(" and stopped because ").stated(idle);
            }
        }
        if observed.status.is_some()
            && let Some(hold) = observed.status_refusal
        {
            detail = hold_sentence(
                detail.stated("; the last question to the service was turned back: "),
                hold,
                writer,
            );
        }
        if let Some(hold) = observed.pass_hold {
            detail = hold_sentence(
                detail.stated("; the last pass that carried work was held back: "),
                hold,
                writer,
            );
        }
        if observed.status_unanswered {
            detail = detail.stated(
                "; the service did not answer the last question in time, so the answer above may \
                 be out of date",
            );
        }
        if observed.release_pending {
            detail = detail.stated(
                "; the ciphertext of finished backups could not all be removed from this host's \
                 disk, so no new backup is made until it is",
            );
        }
        // What the service named when it had no capacity ends the line, once, after every clause
        // the check adds, whichever of the holds the line tells said it.
        let named = [observed.status_refusal, observed.pass_hold]
            .into_iter()
            .flatten()
            .map(capacity_named)
            .fold(Offered::default(), Offered::either);
        if !named.is_empty() {
            detail = crate::capacity::listed(detail, named);
        }
        let backup_on = observed
            .status
            .as_ref()
            .is_some_and(|status| status.backup == BackupState::On);
        let well = state == TokenState::Usable
            && backup_on
            && observed.status_refusal.is_none()
            && observed.pass_hold.is_none()
            && !observed.status_unanswered;
        // An answer that backup storage is off is the newest fact only while no later question to
        // the service was turned back.
        let backup_off = observed.status.is_some()
            && !backup_on
            && !observed.status_unanswered
            && observed.status_refusal.is_none();
        let remedy = if well {
            None
        } else if other_account {
            Some(if storage {
                "Sign this host in as the account its backups belong to with `kr account \
                 sign-in --storage`, or run `kr backup setup --replace` to back up the account \
                 it is signed in as."
            } else {
                "Sign this host in as the account its backups belong to with `kr account \
                 sign-in`, or run `kr backup setup --replace` to back up the account it is \
                 signed in as."
            })
        } else if state != TokenState::Usable {
            Some(state.remedy(storage))
        } else if backup_off {
            Some("Turn backup storage on for the account.")
        } else {
            // The newest fact decides: a status read the service turned back is newer than the pass
            // before it, and, while the answer in hand says storage is off, it is the pass's hold
            // that is old.
            let held = if observed.status.is_some() && !backup_on {
                observed.status_refusal
            } else {
                match (observed.pass_hold, observed.status_refusal) {
                    // What only a person can mend outranks what passes by itself, and between two
                    // that need one the question asked last decides.
                    (Some(pass), Some(refusal)) => Some(refusal.and(pass)),
                    (pass, refusal) => pass.or(refusal),
                }
            };
            match held {
                Some(hold) => Some(remedy_for(hold)),
                None => Some("Run `kr doctor` again once the service answers."),
            }
        };
        DoctorCheck::new(
            "managed-storage",
            if storage {
                "This host reaches its storage service"
            } else {
                "This host reaches its managed storage service"
            },
            if well {
                DoctorStatus::Ok
            } else {
                DoctorStatus::Warning
            },
            detail,
            remedy,
        )
    }

    /// What `kr doctor` says of a host that runs no storage service: one whose document selects
    /// none, or one whose route is closed (`closed`, given only when the document selects it).
    #[must_use]
    pub fn unconfigured_check(
        closed: Option<&crate::service::net::platform_proxy::Closed>,
    ) -> DoctorCheck {
        if let Some(closed) = closed {
            return closed.unreached_check(
                "managed-storage",
                "This host reaches its managed storage service",
                "the managed storage service this host's configuration selects is not reached, ",
                ", so this host uploads nothing until it starts again with a setting it can use",
            );
        }
        DoctorCheck::new(
            "managed-storage",
            "This host reaches its managed storage service",
            DoctorStatus::NotApplicable,
            Sentence::new()
                .stated("no managed storage service is selected, so this host uploads nothing"),
            None,
        )
    }
}

impl Drop for BackupRuntime {
    fn drop(&mut self) {
        // Ends the exchange in flight with the daemon. A store step that has begun finishes first,
        // because the task is cancelled only where it waits.
        if let Some(task) = self
            .task
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            task.abort();
        }
    }
}

/// What the carrier does for as long as the daemon lives.
async fn drive(
    mut uploader: Uploader,
    shared: Arc<Shared>,
    backup: Arc<BackupService>,
    timer: Arc<dyn Timer>,
) {
    let mut backoff = Backoff::default();
    // The first question to the service is the host's own, made as it starts. What the service says
    // to it binds the carrier like any other answer: a delay it names is waited out before the
    // first pass, and a refusal only a person can mend is waited for as one.
    let mut next = None;
    if let Some(Owed { until, left }) = shared.quiet.owed() {
        // The question the host asked about a publication an earlier run sent was turned back with
        // a delay, which binds this one too. A host that starts under a privacy fence is not held
        // by it: the fence is raised again before this task runs, and its permit ends this wait at
        // once.
        next = Some(Wait::Owed {
            until,
            duration: left,
        });
    } else if shared.token_usable().await
        && let Some(hold) = shared.read_status().await
    {
        next = Some(shared.after(hold, &mut backoff));
    }
    loop {
        shared.begun.send_modify(|begun| *begun += 1);
        let wait = match next.take() {
            Some(wait) => wait,
            // The epoch of the account binding is noted here, once for the iteration: a request
            // that asks for its token after a replacement committed is refused, whatever its
            // checks before said.
            None => {
                crate::backup::binding::in_iteration(
                    backup.binding().read().epoch,
                    shared.carry(&mut uploader, &backup, &mut backoff),
                )
                .await
            }
        };
        shared.passes.send_modify(|passes| *passes += 1);
        shared.wait(wait, &*timer).await;
    }
}

/// Says what a hold is, in words this build wrote. The writer's key identifier is named where the
/// remedy is to enrol it.
fn hold_sentence(detail: Sentence, hold: Hold, writer: KeyId) -> Sentence {
    if let Some(kind) = hold.login {
        return detail
            .stated(kind.clause())
            .stated("; backup waits until the host restarts");
    }
    match hold.code {
        ErrorCode::QuotaExceeded => {
            detail.stated("the service reports no backup allowance for the account, or no account")
        }
        ErrorCode::PermissionDenied => detail
            .stated(
                "the service refused a request as not permitted, which is what it answers when \
                 nobody has enrolled this host's writer key (its identifier starts, in \
                 hexadecimal, ",
            )
            .hexadecimal(u64::from_be_bytes(
                writer.as_bytes()[..8].try_into().unwrap_or([0; 8]),
            ))
            .stated(") or when the account may not do this"),
        ErrorCode::HostNotConfigured => {
            detail.stated("the service is not configured for backup storage")
        }
        ErrorCode::RateLimited | ErrorCode::ServiceCapacity if !hold.offered.is_empty() => {
            detail.stated(crate::capacity::BACKUP_COLLECTIONS)
        }
        ErrorCode::RateLimited | ErrorCode::ServiceCapacity | ErrorCode::UpstreamUnavailable => {
            detail.stated("the service is busy or unreachable, and this host asks again")
        }
        _ => detail.stated("the service turned a request back"),
    }
}

/// What a hold that says the service has no managed capacity named, which the line ends with, and
/// nothing for any other hold.
fn capacity_named(hold: Hold) -> Offered {
    match hold.code {
        ErrorCode::RateLimited | ErrorCode::ServiceCapacity => hold.offered,
        _ => Offered::default(),
    }
}

/// What a person does about a hold.
const fn remedy_for(hold: Hold) -> &'static str {
    if let Some(kind) = hold.login {
        return crate::config::proxy_login::remedy_for_kind(kind);
    }
    match hold.code {
        ErrorCode::QuotaExceeded => {
            "Sign the host in to an account with a backup allowance, or raise the allowance."
        }
        ErrorCode::PermissionDenied => {
            "If nobody has yet, have the account's owner enrol this host's writer key as a \
             backup writer."
        }
        ErrorCode::HostNotConfigured => {
            "Tell the service's operator that backup storage is not configured."
        }
        ErrorCode::RateLimited | ErrorCode::ServiceCapacity if !hold.offered.is_empty() => {
            "This host asks again by itself."
        }
        _ => "This host asks again by itself. Check that the service is reachable.",
    }
}

#[cfg(test)]
mod tests {
    use std::future::poll_fn;
    use std::pin::pin;
    use std::task::{Context, Poll};

    use tokio::sync::{Notify, watch};
    use tokio::task::coop;

    use super::Shared;

    /// The wait of a carrier with nothing owed: the first of its three signals ends it.
    async fn the_three_signals(work: &Notify, fence: &Notify, person: &Notify) {
        tokio::select! {
            () = work.notified() => {}
            () = fence.notified() => {}
            () = person.notified() => {}
        }
    }

    /// Takes every unit of the task's budget for the rest of this poll, as the I/O of a task does,
    /// through the runtime's own budget call, and says how many units it took.
    fn spend_the_budget(context: &mut Context<'_>) -> u32 {
        let mut units = 0;
        while units < 1_000 && coop::has_budget_remaining() {
            let Poll::Ready(unit) = coop::poll_proceed(context) else {
                break;
            };
            unit.made_progress();
            units += 1;
        }
        units
    }

    #[tokio::test]
    async fn the_signal_is_raised_by_a_poll_that_asked_each_signal_and_not_by_the_budget() {
        let settled = watch::channel(false).0;
        let (work, fence, person) = (Notify::new(), Notify::new(), Notify::new());

        // A permit is stored and the task has no budget left when the wait begins: the runtime
        // returns `Pending` before it asks a signal, and the signal has to stay down until the
        // permit is taken.
        fence.notify_one();
        let mut wait = pin!(Shared::say_when_nothing_stands(
            &settled,
            true,
            the_three_signals(&work, &fence, &person)
        ));
        let mut spent = None;
        poll_fn(|context| {
            if spent.is_none() {
                spent = Some(spend_the_budget(context));
                assert!(!coop::has_budget_remaining(), "the budget is spent");
            }
            let poll = wait.as_mut().poll(context);
            if poll.is_pending() {
                assert!(
                    !*settled.borrow(),
                    "the wait went pending on a spent budget with a permit stored, and the signal \
                     says that nothing stands"
                );
            }
            poll
        })
        .await;
        assert!(
            spent.is_some_and(|units| units > 0),
            "the case spent budget"
        );
        assert!(!*settled.borrow(), "the wait ended and lowered the signal");

        // The poll that follows has its budget, asks each signal, and finds none with a permit.
        assert!(coop::has_budget_remaining(), "a new poll has its budget");
        let mut wait = pin!(Shared::say_when_nothing_stands(
            &settled,
            true,
            the_three_signals(&work, &fence, &person)
        ));
        poll_fn(|context| {
            assert!(wait.as_mut().poll(context).is_pending());
            Poll::Ready(())
        })
        .await;
        assert!(
            *settled.borrow(),
            "every signal was asked and none held a permit"
        );
        person.notify_one();
        wait.await;
        assert!(
            !*settled.borrow(),
            "the signal ended the wait and lowered it"
        );
    }
}

#[cfg(test)]
mod proxy_login_readers {
    use kr_client::error::ClientError;
    use kr_transport::proxy::ProxyLoginKind;

    use super::*;
    use crate::config::proxy_login::remedy_for_kind;

    /// KR-REQ-10.02: the doctor's remedy for a backup hold that a proxy login stopped says how to
    /// apply a login, not that the host asks again by itself; a hold with the same code and no
    /// kind keeps the automatic-retry remedy.
    #[test]
    fn kr_req_10_02_the_backup_remedy_for_a_proxy_login_stop_is_not_an_automatic_retry() {
        for kind in [
            ProxyLoginKind::Refused,
            ProxyLoginKind::Unsupported,
            ProxyLoginKind::ClearTextTarget,
        ] {
            let hold = Hold::of(&ClientError::ProxyLogin(kind));
            assert_eq!(remedy_for(hold), remedy_for_kind(kind));
            assert!(!remedy_for(hold).contains("asks again"), "{kind:?}");
        }
        let automatic = Hold::of(&ClientError::ProxyLogin(ProxyLoginKind::Needed));
        assert!(remedy_for(automatic).contains("asks again by itself"));
    }

    fn ordinary() -> Hold {
        Hold {
            code: ErrorCode::ServiceCapacity,
            retry_after: None,
            offered: Offered::default(),
            login: None,
        }
    }

    fn stopped() -> Hold {
        Hold::of(&ClientError::ProxyLogin(ProxyLoginKind::Refused))
    }

    /// A pass that carried work and was held back by `hold`.
    fn held_work(hold: Hold) -> PassReport {
        PassReport {
            hold: Some(hold),
            ..PassReport::default()
        }
    }

    /// A pass that was turned back at its first question by `hold`.
    fn turned_back(hold: Hold) -> PassReport {
        PassReport {
            idle: Some(Idle::Unavailable {
                reason: "the service could not be asked".to_owned(),
            }),
            hold: Some(hold),
            ..PassReport::default()
        }
    }

    /// KR-REQ-10.02: an ordinary hold of the last pass's work does not hide a later stop of the
    /// proxy's login, in either order, so the carrier makes no pass when work or a freed disk wakes
    /// it; two ordinary holds wait on their timers as before.
    #[test]
    fn kr_req_10_02_an_ordinary_hold_does_not_hide_a_login_stop_in_either_order() {
        let mut observed = Observed::default();
        observed.note_pass(&held_work(ordinary()), false, false);
        assert!(
            !observed.waits_for_restart(),
            "an ordinary hold waits on a timer"
        );
        observed.note_pass(&turned_back(stopped()), false, false);
        assert_eq!(
            observed.pass_hold,
            Some(ordinary()),
            "the pass's hold stands"
        );
        assert_eq!(observed.status_refusal, Some(stopped()));
        assert!(
            observed.waits_for_restart(),
            "the stop of the later question lasts until the host restarts"
        );

        let mut observed = Observed::default();
        observed.note_pass(&held_work(stopped()), false, false);
        observed.note_pass(&turned_back(ordinary()), false, false);
        assert_eq!(observed.pass_hold, Some(stopped()));
        assert_eq!(observed.status_refusal, Some(ordinary()));
        assert!(
            observed.waits_for_restart(),
            "an ordinary refusal of a later question does not end the stop"
        );

        let mut observed = Observed::default();
        observed.note_pass(&held_work(ordinary()), false, false);
        observed.note_pass(&turned_back(ordinary()), false, false);
        assert!(!observed.waits_for_restart());
    }

    /// KR-REQ-10.02: a pass that the proxy's login stopped while the host signed in again leaves
    /// the stop standing, whatever held the work before, and the doctor says the backup waits until
    /// the host restarts.
    #[test]
    fn kr_req_10_02_a_login_stop_in_a_pass_that_spans_a_sign_in_waits_until_the_restart() {
        let mut observed = Observed::default();
        observed.note_pass(&held_work(ordinary()), false, false);
        observed.note_pass(&held_work(stopped()), true, false);
        assert_eq!(observed.pass_hold, Some(stopped()));
        assert!(
            observed.waits_for_restart(),
            "no timer and no pass until the restart"
        );
        let writer = AuthorisationKeyPair::generate()
            .expect("a writer key")
            .key_id();
        let check = DoctorCheck::new(
            "managed-storage",
            "This host reaches its managed storage service",
            DoctorStatus::Warning,
            hold_sentence(Sentence::new(), observed.pass_hold.expect("a hold"), writer),
            None,
        );
        assert!(
            check
                .detail()
                .contains("backup waits until the host restarts"),
            "{}",
            check.detail()
        );
    }

    /// A carrier's shared state with nothing owed, over a host that is signed in to nothing.
    fn shared() -> (Shared, tempfile::TempDir) {
        let runtime = tempfile::tempdir().expect("a runtime directory");
        let binding = crate::backup::binding::Binding::unbound();
        let account = Arc::new(HostAccount::new(
            Arc::new(kr_crypto::store::MemoryStore::default()),
            kr_protocol::ids::EnvironmentId::new(kr_protocol::scalars::Uuid::from_bytes([9; 16])),
            runtime.path(),
            Err(kr_protocol::host_account::SignInUnavailable::NotUsable),
            None,
        ));
        let origin = GatewayOrigin::new("https://storage.example").expect("an origin");
        let shared = Shared {
            storage: Arc::new(kr_client::services::NullService),
            account: account.bound_tokens_for(origin.as_str(), Arc::clone(&binding)),
            sign_in: account,
            binding,
            origin: origin.as_str().to_owned(),
            writer_key_id: AuthorisationKeyPair::generate()
                .expect("a writer key")
                .key_id(),
            signals: Arc::new(BackupSignals::default()),
            observed: Mutex::default(),
            quiet: Arc::new(Quiet::new(crate::testing::HeldTimer::automatic())),
            passes: tokio::sync::watch::channel(0).0,
            begun: tokio::sync::watch::channel(0).0,
            #[cfg(feature = "testing")]
            settled: tokio::sync::watch::channel(false).0,
        };
        (shared, runtime)
    }

    /// KR-REQ-10.02: a pass that the proxy's login stopped while the host signed in again waits for
    /// work, a fence or a person and asks for no token check, and a pass held by an ordinary hold
    /// over the same sign-in looks at the token again soon.
    #[test]
    fn kr_req_10_02_a_login_stop_in_a_pass_that_spans_a_sign_in_asks_for_no_token_check() {
        let (shared, _runtime) = shared();
        let mut backoff = Backoff::default();
        assert_eq!(
            shared.absorb(&held_work(stopped()), true, false, &mut backoff),
            Wait::Signals,
            "no timer mends the stop, whichever account it was asked for"
        );
        assert!(shared.observed().waits_for_restart());
        assert_eq!(
            shared.absorb(&held_work(ordinary()), true, false, &mut backoff),
            Wait::Timed {
                duration: TOKEN_CHECK,
                wakeable: true
            },
            "an ordinary hold of a pass that spans a sign-in looks at the token again soon"
        );
    }

    /// KR-REQ-10.02: a hold that the proxy's login stopped and that a person would also have to
    /// mend is not the token to wait for: no token check is asked for, and the hold stands until
    /// the host restarts. A hold that only a person can mend is still the token's, as before.
    #[test]
    fn kr_req_10_02_a_login_stop_that_needs_a_person_too_asks_for_no_token_check() {
        let person = Hold {
            code: ErrorCode::QuotaExceeded,
            ..ordinary()
        };
        let combined = person.and(stopped());
        assert!(combined.needs_a_person() && combined.waits_for_restart());
        assert!(
            !token_is_what_refused(Some(combined), false, false),
            "a stop that lasts until the restart is not the token's"
        );
        assert!(token_is_what_refused(Some(person), false, false));
        assert!(!token_is_what_refused(Some(person), true, false));
        assert!(!token_is_what_refused(Some(person), false, true));
        assert!(!token_is_what_refused(None, false, false));

        let mut observed = Observed::default();
        observed.note_pass(&held_work(combined), false, false);
        assert_eq!(observed.pass_hold, Some(combined));
        assert!(observed.waits_for_restart());
        assert!(!observed.token_blocked);
    }
}
