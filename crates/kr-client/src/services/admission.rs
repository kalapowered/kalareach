//! Pairing admission: reaching a host through a managed relay before pairing with it.
//!
//! A managed relay carries a payload only under a lease, and a lease needs a payer and a pair that
//! has already paired. A device that has never paired with a host therefore cannot reach it through
//! such a relay, whether or not the host holds a lease with another device, unless the managed
//! service has told that relay to forward the pairing exchange between the two. That statement is
//! an admission: bounded in bytes and time, drawn from the service's free-service abuse budget, with
//! no payer and no session access. Asking for one is [`PairingAdmissionService::admit`].
//!
//! What a pairing needs from the rest of this module is [`PairingAdmissions`]: it decides which of a
//! host's relays are the managed service's, asks for an admission as the device starts to dial
//! unless the release gate is closed, keeps the answer so that the re-dials of one attempt share
//! it, and never lets any of it stop a dial. A relay that is not the managed service's is never
//! named to it.
//!
//! # What the cache keeps, and for how long
//!
//! One entry per relay and host. An admission is kept until half a minute before it ends. An
//! answer that the service is unable (the free budget is spent, a network asked too often) is kept
//! for the longer of the delay the service named and a minute, so that a dial that fails afterwards
//! can say why; whether to ask again is a separate time, the delay the service named, or twenty
//! seconds when it named none. A pair that holds a lease needs nothing, and a relay that is not the
//! service's is not asked about again, for a minute and for ten minutes. A dial marks its entry
//! doubtful when it starts and clears the mark only when it connects, so a dial that was cut short
//! leaves it doubtful without anything running when it is cut, and a later dial asks again after
//! twenty seconds. No entry is asked about more than three times between connections, and the
//! count starts again ten minutes after the last request, which is when what that request got has
//! ended. Until then a refusal from the service goes on explaining a failed dial, though the minute
//! it is kept for has passed, because nothing asks again to renew it. It also stands for as long as
//! the request that was made as it stood is alive, so that a dial lost in that time is not told the
//! host is out of reach for want of an answer that the request is about to confirm or replace. So an
//! answer explains a failed dial for its keep time, while the asks for its entry are used up and the
//! ten minutes after the last of them have not ended, and while the request made under it is alive,
//! and never after a newer answer has replaced it. A stop of requests, below, holds back the next
//! ask, and keeps every answer that stands to its end.
//!
//! A request is alive while its task has not finished: the entry holds the task, stored in the
//! same locked step as the count and the time of the ask, so one request for an entry is alive at
//! a time, in every order. The cache puts no bound of its own on a request, because a bound read
//! from a clock is passed while a process that is not polled (a phone suspends the application
//! with an exchange open) sees nothing end. An exchange with the service ends at its deadline once
//! its task is polled (`HttpDeadlines::total`, twenty seconds as the product builds it), and a
//! task that panicked or was dropped is finished, so a mark cannot stay for want of an end. A
//! service whose future never ends keeps its request alive, and that stops every ask for the
//! entry, as it does without this note.
//!
//! What a kept answer explains is one of two things, told apart by what the service named. An answer
//! that names the paths that still work is exhausted capacity, and the list and the delay are kept
//! with it. An answer that names none, and a refusal in the service's own envelope with a status of
//! the 5xx class, is a fault of the service: no list, and the delay when one was named. Both are
//! kept for as long as each other and asked again at the moments a refusal always was; a transport
//! failure and an answer that is not the service's envelope explain nothing.
//!
//! A service that answers that it does not serve the request (it has no such route) or that this
//! device is not allowed to ask stops every request for ten minutes, and nothing renews an answer in
//! that time. So while the stop lasts every answer that stands is kept standing to its end, whichever
//! entry it is for and whenever it was read, an answer that a request on its way writes during the
//! stop included. Where a dial's entry holds a standing answer, a dial lost in that time is told
//! what that answer said, not that the host is out of reach; a dial whose entry holds no answer is
//! told that the host is out of reach, as at any other time, unless the release gate is closed
//! (see the note on the gate, below). The end of the stop is the least an
//! answer is kept: an answer that names a longer delay keeps it, and one that had stopped is not
//! brought back. A newer answer that is no refusal replaces a kept one at once, in a stop as at any
//! time, and a dial that connects clears no answer, so a kept one stands to its end after it.
//! Nothing here ever turns the stop itself into a reason a person is told, and nothing here waits
//! for the service past a short bound.
//!
//! # The release gate
//!
//! A cache may hold the release gate ([`PairingAdmissions::gated_by`]). While the gate is closed,
//! because the signed release matrix lists no tier for this build, a dial for one of the service's
//! relays makes no ask: no request, no count of asks, no task and no mark of doubt, and the entry
//! stays as it was. A dial that is lost under it is reported as a release skew
//! ([`RelayRefusal::ReleaseSkew`]), with the paths the signed matrix names in this client's own
//! words and no wait.
//!
//! The gate is read in the locked step of each dial and again when the cache reports, and no
//! verdict is kept. So a service's delay, a used-up window of asks or a request on its way never
//! hides a skew that is found, and a stored skew never outlives the gate: when the gate opens, the
//! report is the service's own word again, and a dial asks by the rules above. An admission, or an
//! answer that needs none, that the cache holds and that has not ended is the service's word until it
//! ends and is not reported as a skew. The cache's lock is taken first and the gate's second; nothing takes them
//! in the other order.
//!
//! One path still reaches the service's client with the gate closed: a skew that is found after the
//! cache has looked and before the request's own check, which is the first step of the request
//! ([`ManagedPairingAdmission::gated_by`]). That check sends nothing and returns
//! [`Asked::Withheld`], and it is the only thing the cache takes for the gate's refusal: what the
//! gate reads when an answer is applied decides nothing, so a refusal or a failure of the service
//! that lands while the gate is closed is kept as it would be with the gate open, with the delay it
//! names, and a withheld request is the gate's when the gate has opened again. The cache keeps a
//! withheld request as a request that failed, with one difference: an admission that is held stays
//! the service's word, as it is for the report, and the failure's twenty seconds move the time a dial
//! asks again for it, which the admission's last thirty seconds do not shorten. A failed renewal at
//! the service, with the gate open or closed, replaces the admission as any failed request does. The
//! ask was counted in the locked step, before the request's task ran, so when it was the third with
//! no connection, no ask is made for the window of ten minutes after it; otherwise a dial asks again
//! twenty seconds after the failure, unless a stop of requests holds the ask back. An unavailable
//! answer that is held keeps what it said and has its time to ask again moved to that moment; an
//! answer that needs no admission is replaced, as by any failed request. The report is not affected:
//! it says skew while the gate is closed and no admission stands, and is the service's word again
//! when the gate opens.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use kr_cbor::signing_value;
use kr_protocol::error::ErrorCode;
use kr_protocol::pairing::NetworkConfig;
use kr_protocol::scalars::{EndpointKey, U64};
use kr_protocol::service::GatewayOrigin;
use serde::{Deserialize, Serialize};
use tokio::task::AbortHandle;

use super::alternatives::Alternatives;
use super::matrix::ReleaseGate;
use super::relay::{ManagedRelayLeaseService, ServiceHttp, ServiceSigner};
use super::{ServiceFuture, relay};
use crate::error::ClientError;

/// The path an admission request is addressed to.
pub const RELAY_ADMISSION_PATH: &str = "/api/relay/admission";

/// The method name an admission request's credential covers.
pub const RELAY_ADMISSION_ISSUE_METHOD: &str = "relay.admission.issue";

/// The domain an admission request's body digest covers.
pub const RELAY_ADMISSION_REQUEST_DOMAIN: &str = "kr-relay-admission-request/1";

/// How many of a host's relays one dial asks the service about.
pub const MOST_RELAYS_ASKED: usize = 3;

/// How long a dial waits for the service to answer, all its requests together, before it connects
/// without the answer.
pub const ANSWER_WAIT: Duration = Duration::from_secs(2);

/// How long before an admission ends the device stops relying on it.
const ENDS_SOON: Duration = Duration::from_secs(30);

/// How long after asking an entry that no dial connected on is asked about again.
const DOUBT_AFTER: Duration = Duration::from_secs(20);

/// The longest an entry is asked about between connections.
const MOST_ASKS: u32 = 3;

/// How long after its last request an entry may be asked about again, though it has been asked
/// [`MOST_ASKS`] times with no connection between: what the last request got has ended by then.
const ASK_WINDOW: Duration = Duration::from_secs(10 * 60);

/// The longest the cache believes a time the service names, so that a figure that is not meant to
/// be believed cannot overflow a clock reading.
const LONGEST_NAMED: Duration = Duration::from_secs(24 * 60 * 60);

/// How long an answer that the service is unable is kept, at least.
const KEEP_UNAVAILABLE: Duration = Duration::from_secs(60);

/// How long a pair that holds a lease is believed to.
const KEEP_NOT_NEEDED: Duration = Duration::from_secs(60);

/// How long a relay that is not the service's is believed not to be.
const KEEP_NOT_MANAGED: Duration = Duration::from_secs(10 * 60);

/// How long every request stops for when the service says it does not serve them.
const SUSPEND: Duration = Duration::from_secs(10 * 60);

/// What a device asks the service for.
#[derive(Clone, PartialEq, Eq)]
pub struct AdmissionRequest {
    /// The endpoint being paired with.
    pub host: EndpointKey,
    /// The endpoint that is pairing: this device's own.
    pub candidate: EndpointKey,
    /// The relay about to be dialled, as the invitation names it.
    pub relay_url: String,
}

/// The body of an admission request, in the one shape both representations come from.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RelayAdmissionIssueBody {
    /// The endpoint being paired with.
    pub host_endpoint_key: EndpointKey,
    /// The endpoint that is pairing.
    pub candidate_endpoint_key: EndpointKey,
    /// The relay about to be dialled.
    pub relay_url: String,
}

impl RelayAdmissionIssueBody {
    /// Builds the body of one request.
    #[must_use]
    pub fn of(request: &AdmissionRequest) -> Self {
        Self {
            host_endpoint_key: request.host,
            candidate_endpoint_key: request.candidate,
            relay_url: request.relay_url.clone(),
        }
    }

    /// The bytes this body's digest is taken over.
    ///
    /// # Errors
    ///
    /// Returns a CBOR error when the body cannot be represented in KR-CBOR-1.
    pub fn signing_input(&self) -> std::result::Result<Vec<u8>, kr_cbor::CborError> {
        Ok(kr_cbor::encode(&signing_value(
            RELAY_ADMISSION_REQUEST_DOMAIN,
            vec![kr_cbor::to_canonical_value(self)?],
        )))
    }
}

/// An admission the service issued and installed.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Admitted {
    relay_url: String,
    relay_instance_id: String,
    expires_in_seconds: u64,
    byte_ceiling: U64,
}

/// Why no admission was issued, and what to do instead.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Unavailable {
    message: String,
    alternatives: Vec<String>,
    #[serde(default)]
    retry_after_seconds: Option<u64>,
}

/// The answer to an admission request, as the service tags it.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum TaggedAnswer {
    Admitted(Admitted),
    NotNeeded,
    NotManaged,
    Unavailable(Unavailable),
}

/// What an admission request was answered with.
///
/// Five answers, and none is a failure of the request: an admission was issued; the pair needs none
/// because it holds a lease; the relay is not one the service carries traffic through; the service
/// cannot admit now, which section 17 reports as unavailable managed capacity with the paths that
/// still work and never as a failure of the host; or the service failed on its side and said so in
/// its own envelope.
#[derive(Clone, PartialEq, Eq)]
pub enum AdmissionAnswer {
    /// An admission is installed at the relay.
    Admitted {
        /// Seconds it lasts, at most, from the answer.
        expires_in_seconds: u64,
        /// The bytes it allows.
        byte_ceiling: u64,
    },
    /// The pair holds a lease, which decides it alone.
    NotNeeded,
    /// The relay is not the managed service's.
    NotManaged,
    /// The service cannot admit now.
    Unavailable {
        /// What happened, in English. Safe to display.
        message: String,
        /// Paths that still work: a direct connection, or a self-hosted relay. None when the cause
        /// is the service's own fault.
        alternatives: Vec<String>,
        /// Seconds after which the same request could succeed, when that is known.
        retry_after_seconds: Option<u64>,
    },
    /// The service refused in its own envelope with a status of the 5xx class: it failed on its
    /// side. An answer that is not its envelope, and an exchange that ended with no answer, are not
    /// this, because nothing in them says the service was reached.
    Faulted {
        /// The code the refusal maps to, which decides whether requests stop for a while.
        code: ErrorCode,
        /// Seconds after which the same request could succeed, when the refusal named them.
        retry_after_seconds: Option<u64>,
    },
}

impl std::fmt::Debug for AdmissionAnswer {
    /// Which answer, and nothing the service wrote.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Admitted { .. } => formatter.write_str("AdmissionAnswer::Admitted"),
            Self::NotNeeded => formatter.write_str("AdmissionAnswer::NotNeeded"),
            Self::NotManaged => formatter.write_str("AdmissionAnswer::NotManaged"),
            Self::Unavailable { .. } => formatter.write_str("AdmissionAnswer::Unavailable"),
            Self::Faulted { .. } => formatter.write_str("AdmissionAnswer::Faulted"),
        }
    }
}

impl From<TaggedAnswer> for AdmissionAnswer {
    fn from(answer: TaggedAnswer) -> Self {
        match answer {
            TaggedAnswer::Admitted(admitted) => Self::Admitted {
                expires_in_seconds: admitted.expires_in_seconds,
                byte_ceiling: admitted.byte_ceiling.get(),
            },
            TaggedAnswer::NotNeeded => Self::NotNeeded,
            TaggedAnswer::NotManaged => Self::NotManaged,
            TaggedAnswer::Unavailable(unavailable) => Self::Unavailable {
                message: unavailable.message,
                alternatives: unavailable.alternatives,
                retry_after_seconds: unavailable.retry_after_seconds,
            },
        }
    }
}

/// What a request for an admission came to, when it did not fail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Asked {
    /// The service was asked and answered.
    Answered(AdmissionAnswer),
    /// The client's own release gate was closed, so nothing was sent and the service said nothing.
    /// The cache keeps this as a request that failed, except that an admission it holds stays.
    Withheld,
}

/// Where pairing admissions are obtained.
pub trait PairingAdmissionService: Send + Sync + std::fmt::Debug {
    /// Asks for an admission for a pair of endpoints at one relay.
    fn admit<'a>(&'a self, request: &'a AdmissionRequest) -> ServiceFuture<'a, Asked>;
}

/// The managed pairing-admission client.
///
/// It speaks over the transport and the signer the lease client does, because it is the same kind
/// of caller with the same credential, and it never reads a body the service did not write.
#[derive(Clone, Debug)]
pub struct ManagedPairingAdmission {
    service: ManagedRelayLeaseService,
}

impl ManagedPairingAdmission {
    /// Builds a client against one gateway.
    #[must_use]
    pub fn new(
        origin: GatewayOrigin,
        http: Arc<dyn ServiceHttp>,
        signer: Arc<dyn ServiceSigner>,
    ) -> Self {
        Self {
            service: ManagedRelayLeaseService::new(origin, http, signer),
        }
    }

    /// The same client, asking `gate` before it sends an admission request: the request's own
    /// check. The cache's look at the gate comes first ([`PairingAdmissions::gated_by`]), so this
    /// one catches a skew that is found between that look and the request.
    #[must_use]
    pub fn gated_by(self, gate: Arc<ReleaseGate>) -> Self {
        Self {
            service: self.service.gated_by(gate),
        }
    }

    /// The origin this client addresses.
    #[must_use]
    pub const fn origin(&self) -> &GatewayOrigin {
        self.service.origin()
    }
}

impl PairingAdmissionService for ManagedPairingAdmission {
    fn admit<'a>(&'a self, request: &'a AdmissionRequest) -> ServiceFuture<'a, Asked> {
        Box::pin(async move {
            if self.service.when_the_gate_is_open().is_err() {
                return Ok(Asked::Withheld);
            }
            self.request(request).await.map(Asked::Answered)
        })
    }
}

impl ManagedPairingAdmission {
    /// Sends the request and reads what the service answers.
    async fn request(&self, request: &AdmissionRequest) -> Result<AdmissionAnswer, ClientError> {
        let body = RelayAdmissionIssueBody::of(request);
        let signing_input = body.signing_input()?;
        let answer = self
            .service
            .post_signed(
                RELAY_ADMISSION_PATH,
                RELAY_ADMISSION_ISSUE_METHOD,
                body,
                signing_input,
                None,
            )
            .await?;
        let data = match relay::data_of(&answer, RELAY_ADMISSION_ISSUE_METHOD) {
            Ok(data) => data,
            // A refusal in the service's envelope under a status of the 5xx class is the
            // service failing on its side. Only here is the status still known.
            Err(ClientError::Refused {
                error,
                retry_after_seconds,
                ..
            }) if (500..600).contains(&answer.status) => {
                return Ok(AdmissionAnswer::Faulted {
                    code: error.code,
                    retry_after_seconds,
                });
            }
            Err(error) => return Err(error),
        };
        serde_json::from_value::<TaggedAnswer>(data)
            .map(AdmissionAnswer::from)
            .map_err(|_| {
                // The service answered, so an admission may have been issued. A caller does not
                // ask again blindly, and nothing about the answer is quoted.
                relay::unreadable(200, "this client cannot read its admission answer")
            })
    }
}

/// The clock the cache reads: the system's, moved forward by whatever a test adds.
///
/// Nothing in the product moves it. It exists so a test decides when a time in the cache passes
/// without waiting for it. A standing clock does not run: it reads what a test has added and nothing
/// else.
#[derive(Clone, Debug, Default)]
pub struct AdmissionClock {
    forward_ms: Arc<AtomicU64>,
    #[cfg(feature = "testing")]
    stands_at: Option<Instant>,
}

impl AdmissionClock {
    /// A clock that does not run.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn standing() -> Self {
        Self {
            forward_ms: Arc::default(),
            stands_at: Some(Instant::now()),
        }
    }

    /// The present moment.
    #[must_use]
    pub fn now(&self) -> Instant {
        #[cfg(feature = "testing")]
        let start = self.stands_at.unwrap_or_else(Instant::now);
        #[cfg(not(feature = "testing"))]
        let start = Instant::now();
        start + Duration::from_millis(self.forward_ms.load(Ordering::SeqCst))
    }

    /// Moves this clock, and every clone of it, forward.
    pub fn advance(&self, by: Duration) {
        let milliseconds = u64::try_from(by.as_millis()).unwrap_or(u64::MAX);
        self.forward_ms.fetch_add(milliseconds, Ordering::SeqCst);
    }
}

/// One relay at which one host is reached.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    relay: String,
    host: EndpointKey,
}

/// What the cache holds of one answer.
#[derive(Clone, Debug)]
enum Held {
    /// Nothing has answered yet.
    Nothing,
    /// An admission is installed until then. `retry_at` is when a dial asks again after a request
    /// that the client's own release gate withheld, which the admission's last thirty seconds do not
    /// shorten.
    Admitted {
        until: Instant,
        retry_at: Option<Instant>,
    },
    /// The service is unable, or failed on its side. `kept_until` is how long the answer explains
    /// a failed dial of itself (a live request for the entry keeps it standing too), and `retry_at` is
    /// when a dial asks again; a request that fails moves `retry_at`
    /// later and lifts `kept_until` to it, and a stop of requests lifts it to the stop's end while the
    /// answer stands. `alternatives` is what the service named, with no entry
    /// for a fault; `retry_after_seconds` is the delay it named, as it named it, and `answered_at`
    /// is when the answer was read.
    Unavailable {
        kept_until: Instant,
        retry_at: Instant,
        alternatives: Alternatives,
        retry_after_seconds: Option<u64>,
        answered_at: Instant,
    },
    /// The pair holds a lease, or the relay is not the service's, until then.
    Needs { until: Instant },
    /// A request failed, and a dial asks again then.
    Failed { retry_at: Instant },
}

/// One entry of the cache. It has no `Debug`: the request's task is a type from outside the
/// workspace, and nothing prints an entry.
#[derive(Clone)]
struct Entry {
    held: Held,
    /// The task of the request that was made at `asked_at`, while there is one. It is stored in
    /// the locked step that counts the ask, and the request is alive while the task has not
    /// finished.
    request: Option<AbortHandle>,
    /// When it was last asked, if it has been.
    asked_at: Option<Instant>,
    /// How many times it has been asked since a dial last connected.
    asks: u32,
    /// Whether a dial started since one last connected.
    in_doubt: bool,
}

impl Entry {
    const fn new() -> Self {
        Self {
            held: Held::Nothing,
            request: None,
            asked_at: None,
            asks: 0,
            in_doubt: false,
        }
    }

    /// Whether the entry was last asked about [`ASK_WINDOW`] ago or longer.
    fn window_passed(&self, now: Instant) -> bool {
        self.asked_at
            .is_some_and(|asked| now.saturating_duration_since(asked) >= ASK_WINDOW)
    }

    /// Whether the request for this entry is alive: its task has not finished. A task that
    /// panicked or was dropped is finished.
    fn request_alive(&self) -> bool {
        self.request
            .as_ref()
            .is_some_and(|task| !task.is_finished())
    }

    /// Whether the entry holds an answer that the service is unable and that still explains a
    /// failed dial: for as long as it is kept (a stop of requests lifts that time to its end), while
    /// the asks for the entry are used up (three requests with no connection, until the ten minutes
    /// after the last), because nothing renews it while no request is made, and for as long as the
    /// request that was made while it stood is alive. That request decides what the entry holds
    /// next, and a dial that is lost before then is told no less than the entry said a moment
    /// before. A request that is made while the answer has stopped drops it, so what is kept,
    /// counted or awaited here is an answer that stood when the last request was made, and a newer
    /// answer replaces it as soon as it is read.
    fn answer_stands(&self, now: Instant) -> bool {
        match self.held {
            Held::Unavailable { kept_until, .. } => {
                now < kept_until
                    || (self.asks >= MOST_ASKS && !self.window_passed(now))
                    || self.request_alive()
            }
            _ => false,
        }
    }

    /// Keeps an answer that stands at `now` until `until` at least, as a stop of requests holds back
    /// every ask until then and nothing renews the answer. A time the answer is kept to that is
    /// later stays, and an answer that has stopped is left as it is, so a stop brings back no old
    /// answer.
    fn keep_through(&mut self, now: Instant, until: Instant) {
        if !self.answer_stands(now) {
            return;
        }
        if let Held::Unavailable { kept_until, .. } = &mut self.held {
            *kept_until = (*kept_until).max(until);
        }
    }

    /// Keeps what a request got, read at `now`: an answer replaces what was held, whatever it is.
    /// A request that failed leaves an answer that is still held as it is, apart from two times: the
    /// time the entry asks again moves to the one that the failure gives, and the time the answer is
    /// kept to is lifted to that time when it is earlier.
    fn settle(&mut self, answer: Result<AdmissionAnswer, ClientError>, now: Instant) {
        self.held = match answer {
            Ok(AdmissionAnswer::Admitted {
                expires_in_seconds, ..
            }) => Held::Admitted {
                until: now + named_time(expires_in_seconds),
                retry_at: None,
            },
            Ok(AdmissionAnswer::NotNeeded) => Held::Needs {
                until: now + KEEP_NOT_NEEDED,
            },
            Ok(AdmissionAnswer::NotManaged) => Held::Needs {
                until: now + KEEP_NOT_MANAGED,
            },
            Ok(AdmissionAnswer::Unavailable {
                alternatives,
                retry_after_seconds,
                ..
            }) => Held::Unavailable {
                kept_until: now + kept_for(retry_after_seconds),
                retry_at: now + retry_after_seconds.map_or(DOUBT_AFTER, named_time),
                alternatives: Alternatives::named(alternatives),
                retry_after_seconds,
                answered_at: now,
            },
            // Asked again as any other refusal is, and explained for as long as an unavailable
            // answer is.
            Ok(AdmissionAnswer::Faulted {
                retry_after_seconds,
                ..
            }) => Held::Unavailable {
                kept_until: now + kept_for(retry_after_seconds),
                retry_at: now + after_a_refusal(retry_after_seconds),
                alternatives: Alternatives::none(),
                retry_after_seconds,
                answered_at: now,
            },
            Err(error) => {
                self.failed(retry_delay(&error), now);
                return;
            }
        };
    }

    /// Keeps a request that failed, read at `now`, and a dial asks again after `delay`. A request
    /// that failed says nothing about what the service last said. A word that is still held stood as
    /// the request was made (one that had stopped was dropped then), so it is kept as it is until a
    /// dial asks again, and only that time moves. It moves later: a request is made only once the
    /// word's own retry time has come.
    fn failed(&mut self, delay: Duration, now: Instant) {
        let retry = now + delay;
        if let Held::Unavailable {
            kept_until,
            retry_at,
            ..
        } = &mut self.held
        {
            *retry_at = retry;
            *kept_until = (*kept_until).max(retry);
            return;
        }
        self.held = Held::Failed { retry_at: retry };
    }

    /// Keeps a request that the client's own release gate withheld, read at `now`: no request left,
    /// so the service said nothing. It is a request that failed, with one difference: an admission
    /// stays as it is, and the failure's delay moves the time a dial asks again for it, which the
    /// admission's last thirty seconds do not shorten.
    fn withheld(&mut self, now: Instant) {
        if let Held::Admitted { retry_at, .. } = &mut self.held {
            *retry_at = Some(now + DOUBT_AFTER);
        } else {
            self.failed(DOUBT_AFTER, now);
        }
    }

    /// Whether a dial that starts `now` asks for this entry again. Never while the request for it
    /// is alive, so one request for an entry is on its way at a time, in every order. A service's
    /// future that never ends keeps its request alive and stops the asks for the entry; every
    /// exchange of the product ends at its deadline once its task is polled.
    fn asks_again(&self, now: Instant) -> bool {
        if self.request_alive() || (self.asks >= MOST_ASKS && !self.window_passed(now)) {
            return false;
        }
        match self.held {
            Held::Nothing => true,
            Held::Admitted { until, retry_at } => {
                retry_at.is_none_or(|retry| now >= retry)
                    && (now + ENDS_SOON >= until
                        || (self.in_doubt
                            && self.asked_at.is_some_and(|asked| {
                                now.saturating_duration_since(asked) >= DOUBT_AFTER
                            })))
            }
            Held::Unavailable { retry_at, .. } | Held::Failed { retry_at } => now >= retry_at,
            Held::Needs { until } => now >= until,
        }
    }
}

/// The cache's state.
#[derive(Default)]
struct State {
    entries: HashMap<Key, Entry>,
    /// Until when no request is made, because the service said it does not serve them.
    suspended_until: Option<Instant>,
}

impl State {
    /// While a stop of requests lasts at `now`, keeps every answer that stands to the stop's end,
    /// whichever entry holds it: the stop holds back every ask, so nothing can renew an answer in
    /// that time. It runs after each answer is kept, so that an answer written during the stop is
    /// kept too.
    fn keep_for_the_stop(&mut self, now: Instant) {
        let Some(until) = self.suspended_until.filter(|until| *until > now) else {
            return;
        };
        for entry in self.entries.values_mut() {
            entry.keep_through(now, until);
        }
    }
}

/// What a test hangs on a dial just after its locked step: it is given the candidate the dial was
/// made with, and the dial waits for what it returns.
#[cfg(feature = "testing")]
type DialHook = Arc<
    dyn Fn(EndpointKey) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
        + Send
        + Sync,
>;

/// The managed service's admissions for the relays a device dials, asked for as it dials.
///
/// See this module's note on what is kept and for how long.
#[derive(Clone)]
pub struct PairingAdmissions {
    service: Arc<dyn PairingAdmissionService>,
    origin: url::Url,
    clock: AdmissionClock,
    wait: Duration,
    state: Arc<Mutex<State>>,
    /// The release gate the cache asks, when one is attached.
    gate: Option<Arc<ReleaseGate>>,
    /// The hook a test set, if any. It is in builds with the `testing` feature alone, which no
    /// shipped build turns on.
    #[cfg(feature = "testing")]
    after_locked_step: Option<DialHook>,
}

impl std::fmt::Debug for PairingAdmissions {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PairingAdmissions")
            .finish_non_exhaustive()
    }
}

impl PairingAdmissions {
    /// Admissions asked of `service`, for the relays that belong to the service at `origin`.
    ///
    /// # Errors
    ///
    /// Returns an error when `origin` is not a URL.
    pub fn new(
        service: Arc<dyn PairingAdmissionService>,
        origin: &GatewayOrigin,
    ) -> std::result::Result<Self, ClientError> {
        let origin = url::Url::parse(origin.as_str()).map_err(|_| {
            ClientError::refusal(
                ErrorCode::InvalidArgument,
                "the managed service's origin is not a URL".into(),
            )
        })?;
        Ok(Self {
            service,
            origin,
            clock: AdmissionClock::default(),
            wait: ANSWER_WAIT,
            state: Arc::new(Mutex::new(State::default())),
            gate: None,
            #[cfg(feature = "testing")]
            after_locked_step: None,
        })
    }

    /// The same, waiting `wait` for answers before a dial goes on without them. A test sets it.
    #[must_use]
    pub const fn waiting(mut self, wait: Duration) -> Self {
        self.wait = wait;
        self
    }

    /// The same, asking `gate` before it asks the service for anything: while the gate is closed a
    /// dial for one of the service's relays makes no ask, and a dial that is lost is reported as a
    /// release skew.
    #[must_use]
    pub fn gated_by(mut self, gate: Arc<ReleaseGate>) -> Self {
        self.gate = Some(gate);
        self
    }

    /// The same, reading `clock`, so that a test can make time pass.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub fn on_clock(mut self, clock: AdmissionClock) -> Self {
        self.clock = clock;
        self
    }

    /// The same, with `hook` awaited by each dial just after its locked step for each of the
    /// service's relays, whether or not that step asks, given the candidate the dial was made with.
    /// A test holds one dial there while another dial reads the same entry. It is in builds with the
    /// `testing` feature alone, which no shipped build turns on: a build without it has no hook and
    /// no wait at that place.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn after_the_locked_step(
        mut self,
        hook: impl Fn(EndpointKey) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        self.after_locked_step = Some(Arc::new(hook));
        self
    }

    /// Whether `relay` is one of the managed service's, and may be named to it.
    ///
    /// Its host is the service's host, an address included, or a name under the service's own name
    /// by whole labels. Nothing else is ever sent to the service: a device pairing through a
    /// self-hosted relay tells the managed service nothing about it.
    #[must_use]
    pub fn belongs_to_the_service(&self, relay: &str) -> bool {
        let Ok(relay) = url::Url::parse(relay) else {
            return false;
        };
        match (relay.host(), self.origin.host()) {
            (Some(url::Host::Domain(relay)), Some(url::Host::Domain(origin))) => {
                let (relay, origin) = (relay.to_ascii_lowercase(), origin.to_ascii_lowercase());
                relay == origin || relay.ends_with(&format!(".{origin}"))
            }
            (Some(url::Host::Ipv4(relay)), Some(url::Host::Ipv4(origin))) => relay == origin,
            (Some(url::Host::Ipv6(relay)), Some(url::Host::Ipv6(origin))) => relay == origin,
            _ => false,
        }
    }

    /// The relays of `network` that are the service's, at most [`MOST_RELAYS_ASKED`], in order.
    fn relays_of(&self, network: &NetworkConfig) -> Vec<String> {
        network
            .relay_urls
            .iter()
            .map(|hint| hint.as_str().to_owned())
            .filter(|relay| self.belongs_to_the_service(relay))
            .take(MOST_RELAYS_ASKED)
            .collect()
    }

    /// The cache's key for the relay a dial addresses, which is the first of the host's relays.
    fn dialled_key(&self, network: &NetworkConfig, host: &EndpointKey) -> Option<Key> {
        let first = network.relay_urls.first()?.as_str();
        self.belongs_to_the_service(first).then(|| Key {
            relay: normalised(first),
            host: *host,
        })
    }

    /// Whether the release gate is attached and closed.
    fn gate_is_closed(&self) -> bool {
        self.gate
            .as_ref()
            .is_some_and(|gate| gate.closed().is_some())
    }

    /// Asks the service for an admission for each of the host's relays that is its own, and waits
    /// for the answers for a short bound, as a device starts to dial `host`. While the release gate
    /// is closed it asks nothing.
    ///
    /// Nothing here can fail a dial: a service that is down, slow or refusing is the dial's own
    /// business to find out, and a request that has not answered by the bound goes on by itself and
    /// is kept for the next dial.
    pub async fn before_dial(
        &self,
        network: &NetworkConfig,
        host: &EndpointKey,
        candidate: EndpointKey,
    ) {
        let dialled = self.dialled_key(network, host);
        let mut started = Vec::new();

        for relay in self.relays_of(network) {
            let key = Key {
                relay: normalised(&relay),
                host: *host,
            };
            let request = AdmissionRequest {
                host: *host,
                candidate,
                relay_url: relay,
            };
            let asked = {
                let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                // The time is read under the lock, so that a dial that was paused before it cannot
                // keep, as it makes a request, an answer that has stopped since.
                let now = self.clock.now();
                // The gate is read here, in the locked step and before anything else is decided: a
                // closed gate makes no ask, no count, no task and no mark of doubt for this relay,
                // and leaves its entry as it was. The cache's lock is taken first and the gate's
                // second, and nothing takes them the other way.
                if self.gate_is_closed() {
                    None
                } else {
                    let suspended = state.suspended_until.is_some_and(|until| now < until);
                    let entry = state.entries.entry(key.clone()).or_insert_with(Entry::new);
                    let mut asked = None;
                    if !suspended && entry.asks_again(now) {
                        // Only a word that stands as this request is made may outlive its failure.
                        // One that has stopped is dropped now, so that neither the count of asks
                        // nor the request that is on its way brings it back.
                        if matches!(entry.held, Held::Unavailable { .. })
                            && !entry.answer_stands(now)
                        {
                            entry.held = Held::Nothing;
                        }
                        if entry.window_passed(now) {
                            entry.asks = 0;
                        }
                        entry.asks += 1;
                        entry.asked_at = Some(now);
                        // A task of its own, so that a deadline that ends this dial does not end
                        // the request: its answer is kept for the next one. The task is started
                        // and stored in this locked step (a spawn does not wait), with the count
                        // and the time of the ask, so no dial finds the ask counted and its task
                        // not yet stored.
                        let this = self.clone();
                        let task_key = key.clone();
                        let task = tokio::spawn(async move { this.ask(task_key, request).await });
                        entry.request = Some(task.abort_handle());
                        asked = Some(task);
                    }
                    // A dial that starts is in doubt until one connects, whichever relay it
                    // addresses and whether or not it asks now.
                    if dialled.as_ref() == Some(&key) {
                        entry.in_doubt = true;
                    }
                    asked
                }
            };
            #[cfg(feature = "testing")]
            {
                if let Some(hook) = &self.after_locked_step {
                    hook(candidate).await;
                }
            }
            started.extend(asked);
        }

        if !started.is_empty() {
            let _ = tokio::time::timeout(self.wait, futures_util::future::join_all(started)).await;
        }
    }

    /// Asks the service, and keeps what it answers.
    async fn ask(&self, key: Key, request: AdmissionRequest) {
        let asked = self.service.admit(&request).await;
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        // The time is read under the lock, so that answers are applied at times that are in order: a
        // task that was paused between the answer and the lock cannot bring back an answer that has
        // stopped, and an earlier stop cannot replace the end of a later one.
        let now = self.clock.now();
        let answer = match asked {
            Ok(Asked::Answered(answer)) => Ok(answer),
            // The request's own check of the release gate refused it, because the gate closed after
            // the cache looked. The service was not asked and said nothing, whatever the gate reads
            // now, so no refusal of the service starts a stop and an admission that is held stays.
            // The ask stays counted, so the retry controls hold as for any failed request.
            Ok(Asked::Withheld) => {
                if let Some(entry) = state.entries.get_mut(&key) {
                    entry.withheld(now);
                }
                state.keep_for_the_stop(now);
                return;
            }
            Err(error) => Err(error),
        };
        let refused = match &answer {
            Err(error) => Some(error.code()),
            Ok(AdmissionAnswer::Faulted { code, .. }) => Some(*code),
            Ok(_) => None,
        };
        if refused.is_some_and(|code| {
            matches!(
                code,
                ErrorCode::InvalidArgument
                    | ErrorCode::HostNotConfigured
                    | ErrorCode::PermissionDenied
            )
        }) {
            state.suspended_until = Some(now + SUSPEND);
        }
        if let Some(entry) = state.entries.get_mut(&key) {
            entry.settle(answer, now);
        }
        state.keep_for_the_stop(now);
    }

    /// Records that a dial to `host` connected: what the entry was doubtful about is settled.
    pub fn dial_succeeded(&self, network: &NetworkConfig, host: &EndpointKey) {
        let Some(key) = self.dialled_key(network, host) else {
            return;
        };
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = state.entries.get_mut(&key) {
            entry.in_doubt = false;
            entry.asks = 0;
        }
    }

    /// What held a dial to `host` that failed back, when something does: while the release gate is
    /// closed, a release skew with the paths the signed matrix names, in this client's words, and
    /// no wait; otherwise what the service's answer says, when it says anything and that answer
    /// still stands: no free capacity to admit this device through the relay the dial addresses,
    /// with the paths that still work, or a fault of the service itself, each with the device's own
    /// wait: what is left of the time that no ask is made until (0 when it has passed, which a live
    /// request for the entry does not change).
    ///
    /// The gate is read now and its verdict is kept nowhere, so a skew that is found is reported at
    /// once, whatever the service's delay, the asks used up or a request on its way, and one that
    /// is cleared is gone at once. An admission, or an answer that needs none, that still stands is
    /// the service's own word until it ends, and is not reported as a skew. A relay that is not the
    /// service's is never reported.
    ///
    /// It decides what a dial that failed is reported as: a managed relay that cannot admit a
    /// device is not a host that cannot be reached.
    #[must_use]
    pub fn refusal(&self, network: &NetworkConfig, host: &EndpointKey) -> Option<RelayRefusal> {
        let key = self.dialled_key(network, host)?;
        let now = self.clock.now();
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(skew) = self.gate.as_ref().and_then(|gate| gate.closed()) {
            let standing = state.entries.get(&key).is_some_and(|entry| {
                matches!(
                    entry.held,
                    Held::Admitted { until, .. } | Held::Needs { until } if now < until
                )
            });
            if !standing {
                return Some(RelayRefusal::ReleaseSkew {
                    alternatives: Alternatives::own(
                        skew.alternatives().iter().map(|path| path.offered()),
                    ),
                });
            }
        }
        let entry = state.entries.get(&key)?;
        match &entry.held {
            Held::Unavailable {
                retry_at,
                alternatives,
                retry_after_seconds,
                answered_at,
                ..
            } if entry.answer_stands(now) => {
                // What a person is told to wait is the device's own wait: what is left of the latest
                // of the times that no ask is made until (the retry time, which a failed request
                // moves later, the end of the ask window when the asks are used up, the end of a
                // stop of requests), whether or not the service named a delay, and never less than
                // what is left of the delay it named. It is 0 once all of them have passed. A request
                // that is alive past the retry time moves none of them: the figure is 0 though no
                // ask is made until that request ends, unless that request is the third ask (the
                // end of its window is later) or a stop of requests lasts. The answer is kept past
                // its delay while the asks for the entry are used up, and every try before then
                // fails in the same way. At most a day, by the cache's own cap on a delay.
                let asks_again = [
                    Some(*retry_at),
                    retry_after_seconds.map(|named| *answered_at + named_time(named)),
                    entry
                        .asked_at
                        .filter(|_| entry.asks >= MOST_ASKS)
                        .map(|asked| asked + ASK_WINDOW),
                    state.suspended_until,
                ]
                .into_iter()
                .flatten()
                .max()
                .unwrap_or(now);
                let left = asks_again.saturating_duration_since(now);
                let wait = left.as_secs() + u64::from(left.subsec_nanos() > 0);
                Some(if alternatives.is_empty() {
                    RelayRefusal::Fault {
                        retry_after_seconds: wait,
                    }
                } else {
                    RelayRefusal::Capacity {
                        alternatives: alternatives.clone(),
                        retry_after_seconds: wait,
                    }
                })
            }
            _ => None,
        }
    }
}

/// What held a failed dial back: a standing answer of the managed service, or the release gate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RelayRefusal {
    /// The service has no managed capacity to admit this device through the relay now, and named
    /// the paths that still work. This is the service's own word, as it wrote it.
    Capacity {
        /// The paths it named, each as it wrote it. At least one has text.
        alternatives: Alternatives,
        /// The device's own wait: the seconds from now to the latest of the retry time, the end of
        /// the ask window when the asks are used up and the end of a stop of requests, and not
        /// less than what remains of the delay the service named, when it named one. It is 0 once
        /// those have passed. A request that is alive past the retry time moves none of them, so
        /// the figure is 0 though no ask is made until that request ends, unless that request is the
        /// third ask (the end of its window is later) or a stop of requests lasts. At most a day, by
        /// the cache's own cap on a delay.
        retry_after_seconds: u64,
    },
    /// The service failed on its side, and no capacity was refused. An answer that names no path,
    /// and a refusal in its envelope under a status of the 5xx class, are this.
    Fault {
        /// The device's own wait: the seconds from now to the latest of the retry time, the end of
        /// the ask window when the asks are used up and the end of a stop of requests, and not
        /// less than what remains of the delay the service named, when it named one. It is 0 once
        /// those have passed. A request that is alive past the retry time moves none of them, so
        /// the figure is 0 though no ask is made until that request ends, unless that request is the
        /// third ask (the end of its window is later) or a stop of requests lasts. At most a day, by
        /// the cache's own cap on a delay.
        retry_after_seconds: u64,
    },
    /// The signed release matrix lists no tier for this build, so the device asks the service for
    /// nothing, and a dial that was lost is held back by that and not by the host.
    ///
    /// The lines are this client's own words, one for each path the signed matrix names and this
    /// build knows, in the signed order; nothing the service wrote is in them. The variant holds no
    /// wait: the gate is read live, so the report ends when the gate opens and no delay of the
    /// service's stands behind it ([`RelayRefusal::Capacity`] stays the service's own word).
    ReleaseSkew {
        /// The paths that still work, in this client's own words.
        alternatives: Alternatives,
    },
}

/// A relay's URL as the cache compares it: no trailing slash, scheme and host in lower case.
fn normalised(relay: &str) -> String {
    relay.trim_end_matches('/').to_ascii_lowercase()
}

/// A time the service names, in seconds, as the cache holds it.
fn named_time(seconds: u64) -> Duration {
    Duration::from_secs(seconds).min(LONGEST_NAMED)
}

/// How long after a failed request a dial asks again.
fn retry_delay(error: &ClientError) -> Duration {
    match error {
        ClientError::Refused {
            retry_after_seconds,
            ..
        } => after_a_refusal(*retry_after_seconds),
        _ => DOUBT_AFTER,
    }
}

/// How long after a refusal in the service's envelope a dial asks again: the wait it named, and not
/// less than [`DOUBT_AFTER`].
fn after_a_refusal(named: Option<u64>) -> Duration {
    named.map_or(DOUBT_AFTER, |seconds| named_time(seconds).max(DOUBT_AFTER))
}

/// How long an answer that the service is unable is kept: the delay it named, and at least
/// [`KEEP_UNAVAILABLE`].
fn kept_for(named: Option<u64>) -> Duration {
    named
        .map(named_time)
        .unwrap_or_default()
        .max(KEEP_UNAVAILABLE)
}
