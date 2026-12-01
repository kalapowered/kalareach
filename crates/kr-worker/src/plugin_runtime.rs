//! The worker's link to the plugin runtime.
//!
//! A binding whose package ships a component is registered with the plugin runtime, the one
//! process per environment that hosts component instances. The runtime is started when a worker
//! first needs it, by the control daemon; this link asks the daemon for it, connects to it directly
//! and registers the bindings, and the daemon is not in that path afterwards. A daemon that
//! restarts leaves every registration where it is.
//!
//! # What the link holds
//!
//! Nothing the broker decides. Which bindings want a component, and which component, is the
//! broker's ([`Broker::component_wants`]); where each stands is reported back
//! ([`Broker::set_component_state`]). The link keeps the connection and the set of registrations it
//! made on it, and it reads the broker's set fresh each time round, so a binding that was forgotten,
//! disabled or made while a registration was under way is brought into line by the next pass
//! rather than by a case of its own: a registration that finished for a binding that has gone is
//! unbound by the pass that finds it registered and not wanted.
//!
//! It holds no lock of the broker across a call to the runtime, and the broker never waits for it.
//! A runtime that is slow, silent or gone changes what the link reports, and nothing else: the
//! terminal, the native gateway and every request in the broker's ledger go on as they were.
//!
//! # When it asks
//!
//! Only while some binding wants a component. A session that never runs a program whose package
//! ships one asks for nothing, and neither does one whose last such binding has ended: it unbinds,
//! drops its connection, and the runtime holds nothing of it.
//!
//! # What the link does once a component is registered
//!
//! A binding is reported `Registered` as soon as the runtime has its component, and is offered
//! observations (`crate::plugin_observation`) only once the link has made it ready. A component
//! registered again after the runtime was lost is a new instance and holds nothing, unless the link
//! can give it the state it took from it: on a session that can replay (the fourth protocol, to a
//! host whose writer is open) the link takes the state of a binding that has been offered events
//! and has been quiet for two seconds (or whose last attempt is a minute old, or that was never
//! asked), with what the component had consumed, and holds it in the lane with the window of what
//! was offered since. A binding registered again is restored from that state at the position it
//! covers and replayed what the window holds above it (the pump does that, and proves it with the
//! host's report of what the instance consumed); where that cannot be done, or the replay does not
//! hold, the link unbinds the binding and registers it again, and the pump gives the new component
//! the requests the broker holds for it before anything else. Every thirty seconds the link asks
//! the runtime what it is doing; a runtime that does not answer twice running is treated as lost.
//!
//! # When the runtime is lost
//!
//! The connection ends when the runtime does. Every registration on it is gone, and each binding
//! is reported unavailable with the reason. The link asks the daemon again at once for the first
//! loss of a run, and after a wait that doubles from half a second to thirty for the ones after,
//! or when the daemon asked it to wait, whatever else wakes it meanwhile; a link that nothing wants
//! the runtime of any more forgets the wait, and the next binding that wants a component asks at
//! once. The daemon starts a replacement under its own bound, and the link registers every wanted
//! binding again.
//! A binding whose component the runtime disabled after its faults stays disabled: the broker holds
//! that, and does not want it again.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Weak};
use std::time::Duration;

use kr_ipc::paths::EnvironmentPaths;
use kr_plugin_sdk::digest::PayloadDigest;
use kr_plugin_sdk::identity::PluginIdentity;
use kr_plugin_sdk::ids::RepositoryGeneration;
use kr_plugin_sdk::version::PackageVersion;
use kr_plugin_service::client::{PluginClient, RegistrationNo};
use kr_plugin_service::error::ServiceError;
use kr_plugin_service::notices::{ConsumedDelivered, Delivered, Delivery};
use kr_plugin_service::protocol::{ComponentSource, Notice};
use kr_plugin_service::protocol4::{RecordState, Through};
use kr_plugin_service::vocabulary::{BindingActivity, BindingFacts};
use kr_protocol::admission::{
    ComponentState, PluginRuntimeState, PluginRuntimeUnavailable, PluginRuntimeWanted,
};
use kr_protocol::envelope::ControlFrame;
use kr_protocol::ids::{BrokerBindingId, SessionId};

use crate::broker::Broker;
use crate::broker::component::{ComponentNote, ComponentWant, Execution, FaultNote};
use crate::broker::observation::{NotRestored, ObservationLane};
use crate::broker::window::{Cursor, Held};
#[cfg(feature = "testing")]
use crate::plugin_link_trace as link_trace;
use crate::plugin_observation::{CALL_WAIT, held_under, service_id};

/// How long a request to the control daemon is given.
///
/// The daemon answers once the runtime is running, which can mean starting it, and it gives that
/// the runtime's own wait for its acceptance; this is longer, so the answer is the daemon's own.
const ASK_DEADLINE: Duration = Duration::from_secs(45);

/// The longest the link leaves between two attempts to reach the runtime.
const LONGEST_DELAY: Duration = Duration::from_secs(10 * 60);

/// How long a connection must have lasted before a loss of it is the first of a run again.
const STEADY: Duration = Duration::from_secs(60);

/// How long a binding the runtime refused is left before it is offered again, the first time; each
/// refusal after doubles it, up to [`LONGEST_DELAY`].
///
/// A refusal can be the runtime's own and pass: its registration deadline, a full queue of reads,
/// the limit on what one connection holds. A component it cannot take at all is refused again at a
/// cost of one registration each time, which this spaces out.
const REFUSAL_DELAY: Duration = Duration::from_secs(30);

/// How often the runtime is asked what it is doing while a binding is registered.
const HEALTH_EVERY: Duration = Duration::from_secs(30);

/// How many answers to the health question in a row may fail to come before the runtime is taken
/// to be lost.
const HEALTH_FAILURES: u32 = 2;

/// What a binding that is waiting for the runtime is reported as doing, in turn.
const ASKING: &str = "asking the control daemon for the plugin runtime";
const CONNECTING: &str = "connecting to the plugin runtime";
const REGISTERING: &str = "registering with the plugin runtime";

/// What the link needs to reach the control daemon and the runtime.
#[derive(Clone, Debug)]
pub struct RuntimeRequest {
    /// The session this worker serves, which the daemon checks against the process that asks.
    pub session_id: SessionId,
    /// The control daemon's owner-only rendezvous endpoint.
    pub rendezvous: PathBuf,
    /// The environment, whose runtime directory publishes where the runtime is.
    pub environment: EnvironmentPaths,
}

/// Registers the bindings that want a component with the plugin runtime, for as long as the broker
/// lives.
pub async fn link(request: RuntimeRequest, broker: Weak<Broker>) {
    let Some((changes, lane)) = broker
        .upgrade()
        .map(|broker| (broker.component_changes(), broker.observation()))
    else {
        return;
    };
    // The task that offers observations to the registered components lives as long as the link.
    let _pump = AbortOnDrop(tokio::spawn(crate::plugin_observation::pump(Weak::clone(
        &broker,
    ))));
    // The task that tells the runtime whether privacy mode stands likewise.
    let _privacy = AbortOnDrop(tokio::spawn(privacy_sync(Weak::clone(&broker))));
    // The task that asks components to decode the requests they are trusted to decode likewise.
    let _decoder = AbortOnDrop(tokio::spawn(crate::plugin_decoding::decoder(Weak::clone(
        &broker,
    ))));
    #[cfg(feature = "testing")]
    link_trace::start_if_asked();
    let mut link = Link {
        request,
        client: None,
        registered: BTreeMap::new(),
        abandoned: BTreeMap::new(),
        refused: BTreeMap::new(),
        told_facts: BTreeMap::new(),
        pace: Pacing::default(),
        last_reason: None,
        lane,
        health_due: None,
        health_failures: 0,
    };
    loop {
        let Some(wants) = broker.upgrade().map(|broker| broker.component_wants()) else {
            return;
        };
        #[cfg(feature = "testing")]
        link_trace::pass(wants.len());
        let delay = link.settle(&broker, &changes, wants).await;
        link.wait(&broker, &changes, delay).await;
    }
}

/// How long the task that tells the runtime about privacy mode waits before it tries again after a
/// telling the runtime did not acknowledge.
const PRIVACY_RETRY: Duration = Duration::from_secs(1);

/// Tells the plugin runtime whether privacy mode stands, and again each time that changes, for as
/// long as the broker lives.
///
/// The only sender of the request once a connection is published, so the runtime hears the changes
/// in the order they were made; it reads the state and the connection fresh each time round and
/// sends what it finds when either differs from what the runtime was last told, then looks again,
/// since either may have moved while the request was out. A telling that fails is forgotten and
/// tried again, and the worker's own drop of documents and words in privacy mode does not wait
/// for it.
async fn privacy_sync(broker: Weak<Broker>) {
    let Some((lane, calls)) = broker
        .upgrade()
        .map(|broker| (broker.observation(), broker.component_calls()))
    else {
        return;
    };
    // The connection last told, by identity and without keeping it alive, and what it was told.
    let mut told: Option<(Weak<PluginClient>, bool)> = None;
    loop {
        let private = lane.is_private();
        let mut retry = None;
        match calls.client() {
            None => {
                told = None;
                #[cfg(feature = "testing")]
                lane.runtime_was_told(None);
            }
            Some(client) => {
                let current = told.as_ref().is_some_and(|(held, was)| {
                    *was == private && std::ptr::eq(held.as_ptr(), Arc::as_ptr(&client))
                });
                if !current {
                    if client.privacy(private).await.is_ok() {
                        told = Some((Arc::downgrade(&client), private));
                        #[cfg(feature = "testing")]
                        lane.runtime_was_told(Some(private));
                        // Either may have moved while the request was out.
                        continue;
                    }
                    told = None;
                    #[cfg(feature = "testing")]
                    lane.runtime_was_told(None);
                    retry = Some(PRIVACY_RETRY);
                }
            }
        }
        tokio::select! {
            () = lane.privacy_changed() => {}
            () = calls.changed() => {}
            () = async {
                match retry {
                    Some(wait) => tokio::time::sleep(wait).await,
                    None => std::future::pending().await,
                }
            } => {}
        }
    }
}

/// Returns when the plugin runtime is no longer wanted for a binding's component: the binding
/// ended, was forgotten, lost its rich capabilities, or the broker is gone.
///
/// It follows the broker's changes from before it looks, so a change made at any moment after is
/// one it sees, and it takes nothing the link's own wait is woken by.
async fn until_unwanted(
    broker: &Weak<Broker>,
    changes: &crate::broker::component::ComponentChanges,
    binding_id: BrokerBindingId,
) {
    let mut following = changes.follow();
    loop {
        if !broker
            .upgrade()
            .is_some_and(|broker| broker.component_wanted(binding_id))
        {
            return;
        }
        if following.changed().await.is_err() {
            return;
        }
    }
}

/// Ends a task when it is dropped.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// What the link holds of one registration it made on its client.
#[derive(Clone, Copy)]
struct Registered {
    /// The source generation of the binding's instance when it was registered.
    generation: u64,
    /// The number the client minted for the registration.
    number: RegistrationNo,
}

struct Link {
    request: RuntimeRequest,
    client: Option<Arc<PluginClient>>,
    /// The bindings registered on `client`, each with the source generation of its instance when it
    /// was registered, and the number the client minted for the registration: the component holds
    /// what it was offered since, whichever generation the instance has reached.
    registered: BTreeMap<BrokerBindingId, Registered>,
    /// How many registration calls on `client` were given up for each binding because the binding
    /// went while the runtime held the call: the runtime may register any of them all the same, and
    /// each is removed, one for each call, when the runtime next answers a registration or the
    /// health question. A binding the runtime then accepts a registration for is taken out of it,
    /// since the runtime held nothing of the calls that were given up.
    abandoned: BTreeMap<BrokerBindingId, u32>,
    /// The bindings the runtime refused on `client`, and when each may be offered again.
    refused: BTreeMap<BrokerBindingId, Refusal>,
    /// When the runtime may next be reached for.
    pace: Pacing,
    /// Why the runtime was last not reachable, which a binding made while the link waits is told.
    last_reason: Option<String>,
    /// The execution each registered binding's component was last told it is bound to.
    told_facts: BTreeMap<BrokerBindingId, Execution>,
    /// What the worker has to offer the components, what each has missed, and the state held for
    /// each.
    lane: Arc<ObservationLane>,
    /// When the runtime is next asked what it is doing.
    health_due: Option<tokio::time::Instant>,
    /// How many times in a row the runtime did not answer.
    health_failures: u32,
}

/// One binding's refusal by the runtime.
#[derive(Clone, Copy)]
struct Refusal {
    again_at: tokio::time::Instant,
    times: u32,
}

/// When the runtime may next be reached for.
///
/// Every failure to reach it, and every loss of it, fixes a time before which it is not tried
/// again, and a wake for any other reason (a binding made or ended) does not skip that time. After
/// the first loss of a run the next try is at once, because a runtime that ended is replaced by the
/// daemon on the next request; after that the wait doubles from half a second to thirty, and a
/// wait the daemon asked for is that wait.
#[derive(Debug, Default)]
struct Pacing {
    /// How many attempts in a row have ended without the runtime holding the bindings.
    failures: u32,
    connected_at: Option<tokio::time::Instant>,
    not_before: Option<tokio::time::Instant>,
}

impl Pacing {
    /// How much longer to wait before the runtime is reached for, where it is too soon.
    fn held(&self, now: tokio::time::Instant) -> Option<Duration> {
        self.not_before
            .filter(|at| now < *at)
            .map(|at| at.duration_since(now))
    }

    /// How much longer to wait, none where it is not too soon.
    fn remaining(&self, now: tokio::time::Instant) -> Duration {
        self.held(now).unwrap_or(Duration::ZERO)
    }

    /// Notes that the runtime was reached.
    fn connected(&mut self, now: tokio::time::Instant) {
        self.connected_at = Some(now);
        self.not_before = None;
    }

    /// Notes that nothing wants the runtime any more. A wait the daemon asked for is forgotten with
    /// the rest: the next binding that wants a component asks again at once, and the daemon's own
    /// bound on starts is what holds a runtime that keeps ending.
    fn idle(&mut self) {
        *self = Self::default();
    }

    /// Notes that the runtime could not be reached, and that the daemon asked for `asked` before
    /// the next request, where it did.
    fn failed(&mut self, now: tokio::time::Instant, asked: Option<Duration>) {
        self.failures = self.failures.saturating_add(1);
        self.not_before = Some(now + asked.unwrap_or_else(|| self.backoff()));
    }

    /// Notes that a connection to the runtime ended. One that had lasted is the start of a new run
    /// of losses and not a continuation of the last.
    fn lost(&mut self, now: tokio::time::Instant) {
        let steady = self
            .connected_at
            .take()
            .is_some_and(|at| now.duration_since(at) >= STEADY);
        self.failures = if steady {
            1
        } else {
            self.failures.saturating_add(1)
        };
        self.not_before = Some(now + self.backoff());
    }

    /// The wait the failures so far call for: none after the first, then doubling from half a
    /// second.
    fn backoff(&self) -> Duration {
        match self.failures {
            0 | 1 => Duration::ZERO,
            failures => Duration::from_millis(500)
                .saturating_mul(1 << (failures - 2).min(10))
                .min(Duration::from_secs(30)),
        }
    }
}

/// What ended a wait.
enum Event {
    Changed,
    Timer,
    /// A notice from the runtime, or `None` when its connection ended.
    Notice(Option<Notice>),
}

impl Link {
    /// Brings the runtime to what the broker wants of it, keeps up what a registered component
    /// needs, and says how long to leave before the next attempt where this one did not get there.
    async fn settle(
        &mut self,
        broker: &Weak<Broker>,
        changes: &crate::broker::component::ComponentChanges,
        wants: Vec<ComponentWant>,
    ) -> Option<Duration> {
        // The streams producers push at all are the streams some binding takes.
        self.lane.set_wanted(
            wants
                .iter()
                .any(|want| want.observing && want.streams.semantic),
            wants
                .iter()
                .any(|want| want.observing && want.streams.terminal),
        );
        let registering = self.register_wanted(broker, changes, &wants).await;
        let keeping = self.keep_up(broker, &wants).await;
        self.revise_facts(broker, &wants).await;
        match (registering, keeping) {
            (Some(first), Some(second)) => Some(first.min(second)),
            (delay, None) | (None, delay) => delay,
        }
    }

    /// Brings the runtime's registrations to what the broker wants of it.
    async fn register_wanted(
        &mut self,
        broker: &Weak<Broker>,
        changes: &crate::broker::component::ComponentChanges,
        wants: &[ComponentWant],
    ) -> Option<Duration> {
        let wanted: BTreeSet<BrokerBindingId> = wants.iter().map(|want| want.binding_id).collect();

        // A binding whose replay did not hold is unbound, so that it is registered again as a
        // new instance below, whatever state and events the old one holds.
        for binding_id in self.lane.take_resets() {
            if self.registered.contains_key(&binding_id) && !self.reset(broker, binding_id).await {
                return Some(self.pace.remaining(tokio::time::Instant::now()));
            }
        }

        // What is registered and no longer wanted is unbound: its binding ended, was forgotten or
        // lost its rich capabilities, and the instance it holds in the runtime goes with it.
        let gone: Vec<BrokerBindingId> = self
            .registered
            .keys()
            .filter(|binding| !wanted.contains(binding))
            .copied()
            .collect();
        // A binding that ended while the runtime was lost has no registration to unbind, and its
        // view and held state are forgotten here.
        self.lane.forget_unwanted(&wanted);
        for binding_id in gone {
            let Some(client) = self.client.as_ref() else {
                self.registered.clear();
                break;
            };
            #[cfg(feature = "testing")]
            let began = link_trace::began(
                link_trace::Call::Unbind,
                Some(binding_id),
                kr_plugin_service::client::DEFAULT_DEADLINE,
            );
            let unbound = client.unbind(service_id(binding_id)).await;
            #[cfg(feature = "testing")]
            link_trace::ended(began, link_trace::Outcome::of(&unbound));
            match unbound {
                Ok(_) | Err(ServiceError::Protocol { .. } | ServiceError::Disabled { .. }) => {
                    self.registered.remove(&binding_id);
                    self.told_facts.remove(&binding_id);
                    self.lane.forget(binding_id);
                    if let Some(broker) = broker.upgrade() {
                        broker.note_component(binding_id, ComponentNote::Clear);
                    }
                }
                Err(error) => {
                    #[cfg(feature = "testing")]
                    link_trace::lost(link_trace::Why::of(&error));
                    self.lose(broker, &error.to_string());
                    break;
                }
            }
        }
        self.refused
            .retain(|binding_id, _| wanted.contains(binding_id));

        // Nothing wanted, nothing registered: the runtime is not asked for, and a connection to it
        // is not kept.
        if wants.is_empty() {
            if self.registered.is_empty() {
                self.hold(broker, None);
                self.last_reason = None;
                self.pace.idle();
            }
            return None;
        }
        let now = tokio::time::Instant::now();
        let pending: Vec<&ComponentWant> = wants
            .iter()
            .filter(|want| {
                !self.registered.contains_key(&want.binding_id)
                    && self
                        .refused
                        .get(&want.binding_id)
                        .is_none_or(|refusal| refusal.again_at <= now)
            })
            .collect();
        if pending.is_empty() {
            return self.until_a_refusal_is_over(now);
        }
        // A wait the daemon asked for, or a backoff, holds against a wake for any other reason. A
        // binding that came meanwhile is told why the runtime is not being reached for.
        if let Some(wait) = self.pace.held(now) {
            if let Some(reason) = self.last_reason.clone() {
                for want in &pending {
                    report(
                        broker,
                        want.binding_id,
                        ComponentState::Unavailable,
                        Some(&reason),
                    );
                }
            }
            return Some(wait);
        }

        if self.client.is_none() {
            let Some(client) = self.reach(broker, &pending, wants).await else {
                return Some(self.pace.remaining(tokio::time::Instant::now()));
            };
            // Told before the connection is published and before anything is registered on it, so
            // that what the first binding's `bind` draws is judged by privacy mode as it stands. A
            // runtime that cannot be told is a runtime that cannot be reached.
            #[cfg(feature = "testing")]
            let began = link_trace::began(
                link_trace::Call::Privacy,
                None,
                kr_plugin_service::client::DEFAULT_DEADLINE,
            );
            let told = client.privacy(self.lane.is_private()).await;
            #[cfg(feature = "testing")]
            link_trace::ended(began, link_trace::Outcome::of(&told));
            if let Err(error) = told {
                self.stopped(
                    broker,
                    wants,
                    &format!(
                        "the plugin runtime could not be told whether privacy mode stands: {error}"
                    ),
                    None,
                );
                return Some(self.pace.remaining(tokio::time::Instant::now()));
            }
            self.hold(broker, Some(Arc::new(client)));
            self.last_reason = None;
            self.pace.connected(tokio::time::Instant::now());
        }

        let mut heard = false;
        for want in pending {
            let Some(client) = self.client.as_ref() else {
                return Some(self.pace.remaining(tokio::time::Instant::now()));
            };
            // A release whose version the runtime cannot be told is this binding's problem and no
            // other's: it is reported, and offered again with the rest that are refused.
            let identity = match identity_of(want) {
                Ok(identity) => identity,
                Err(reason) => {
                    self.refuse(broker, want.binding_id, &reason);
                    continue;
                }
            };
            report(
                broker,
                want.binding_id,
                ComponentState::Pending,
                Some(REGISTERING),
            );
            // Before the component exists, on the connection it is registered on: a hand-over from
            // here on is made on this connection, and the connection's words are withheld if it is
            // of something made in privacy mode.
            let connection = self.lane.connection();
            #[cfg(feature = "testing")]
            let began = link_trace::began(
                link_trace::Call::Register,
                Some(want.binding_id),
                kr_plugin_service::client::REGISTER_DEADLINE,
            );
            // A call the runtime holds for as long as it likes is given up when its binding goes,
            // and the pass goes on from what the broker wants now: a binding that came meanwhile is
            // registered at once, and not when the call's limit has passed. A call given up while
            // its request is still being written ends the connection, which the link then makes
            // again: a runtime that would have read the request within the limit is not reached
            // by it.
            let facts = facts_of(want, kr_ipc::now_ms().get());
            let source = ComponentSource {
                path: want.component.path.clone(),
                digest: PayloadDigest::from_bytes(*want.component.digest.as_bytes()),
                bytes: want.component.bytes,
            };
            let registration = client.register(
                service_id(want.binding_id),
                &identity,
                &facts,
                &want.executable,
                &source,
            );
            // Checked first, so a binding that has gone already has no registration started.
            let registered = tokio::select! {
                biased;
                () = until_unwanted(broker, changes, want.binding_id) => None,
                registered = registration => Some(registered),
            };
            #[cfg(feature = "testing")]
            link_trace::ended(
                began,
                registered
                    .as_ref()
                    .map_or(link_trace::Outcome::Gone, link_trace::Outcome::of),
            );
            let Some(registered) = registered else {
                let given_up = self.abandoned.entry(want.binding_id).or_insert(0);
                *given_up = given_up.saturating_add(1);
                return Some(Duration::ZERO);
            };
            match registered {
                Ok(registration) => {
                    heard = true;
                    // The runtime refuses a registration of an identifier it holds, so one that it
                    // accepted means it held nothing of a call given up for the same binding, and
                    // there is nothing of that call to remove: removing it would remove this one.
                    self.abandoned.remove(&want.binding_id);
                    // Read now, not with the rest of `want`: the instance may have reached another
                    // execution of its source while the runtime held the registration, and what
                    // the component holds belongs to the one it has now.
                    let generation = generation_now(broker, want);
                    self.registered.insert(
                        want.binding_id,
                        Registered {
                            generation,
                            number: registration.number,
                        },
                    );
                    self.told_facts
                        .insert(want.binding_id, want.execution.clone());
                    self.refused.remove(&want.binding_id);
                    if let Some(strong) = broker.upgrade() {
                        strong.note_component(
                            want.binding_id,
                            ComponentNote::Registration(if registration.cached {
                                format!(
                                    "loaded from the compiled-code cache in {} ms",
                                    registration.elapsed_ms
                                )
                            } else {
                                format!("compiled in {} ms", registration.elapsed_ms)
                            }),
                        );
                    }
                    report(broker, want.binding_id, ComponentState::Registered, None);
                    if !self
                        .make_ready(broker, want, generation, connection, registration.number)
                        .await
                    {
                        // The runtime was lost while the binding's state was restored.
                        let reason = self.last_reason.clone().unwrap_or_default();
                        for want in wants {
                            report(
                                broker,
                                want.binding_id,
                                ComponentState::Unavailable,
                                Some(&reason),
                            );
                        }
                        return Some(self.pace.remaining(tokio::time::Instant::now()));
                    }
                }
                // The runtime answered and said no: this component, not the runtime. The reason is
                // the binding's, and it is offered again after a wait that grows.
                Err(
                    ServiceError::Protocol { detail: reason } | ServiceError::Disabled { reason },
                ) => {
                    heard = true;
                    self.refuse(broker, want.binding_id, &reason);
                }
                Err(error) => {
                    let reason = error.to_string();
                    #[cfg(feature = "testing")]
                    link_trace::lost(link_trace::Why::of(&error));
                    self.lose(broker, &reason);
                    // The binding being registered and those behind it were told a step of the
                    // way; every one that wants a component is told what stopped it.
                    for want in wants {
                        report(
                            broker,
                            want.binding_id,
                            ComponentState::Unavailable,
                            Some(&reason),
                        );
                    }
                    return Some(self.pace.remaining(tokio::time::Instant::now()));
                }
            }
        }
        if heard && !self.unbind_abandoned(broker).await {
            return Some(self.pace.remaining(tokio::time::Instant::now()));
        }
        self.until_a_refusal_is_over(tokio::time::Instant::now())
    }

    /// Removes from the runtime the registrations given up while it held them, which it may have
    /// made all the same, and which it then holds against any later registration of the same
    /// binding: a binding the broker wants again is refused until it is removed, and is registered
    /// at the end of that refusal's wait. It is done once the runtime has answered something since,
    /// and not before: a runtime that answers nothing would hold every call for its limit and be lost
    /// for it, and the registrations the broker wants now would wait behind them. Returns false where
    /// the runtime was lost on the way.
    ///
    /// A binding is unbound once for each call given up for it, since the runtime may hold one
    /// registration of the identifier live while another is still being made, and an unbind takes
    /// out one. One that finds nothing is answered all the same: a call may never have reached the
    /// runtime.
    async fn unbind_abandoned(&mut self, broker: &Weak<Broker>) -> bool {
        while let Some((binding_id, given_up)) = self.abandoned.pop_first() {
            for _ in 0..given_up {
                let Some(client) = self.client.as_ref() else {
                    self.abandoned.clear();
                    return true;
                };
                #[cfg(feature = "testing")]
                let began = link_trace::began(
                    link_trace::Call::Unbind,
                    Some(binding_id),
                    kr_plugin_service::client::DEFAULT_DEADLINE,
                );
                let unbound = client.unbind(service_id(binding_id)).await;
                #[cfg(feature = "testing")]
                link_trace::ended(began, link_trace::Outcome::of(&unbound));
                match unbound {
                    Ok(_) | Err(ServiceError::Protocol { .. } | ServiceError::Disabled { .. }) => {}
                    Err(error) => {
                        #[cfg(feature = "testing")]
                        link_trace::lost(link_trace::Why::of(&error));
                        self.lose(broker, &error.to_string());
                        return false;
                    }
                }
            }
        }
        true
    }

    /// How long until the soonest binding the runtime refused may be offered again, where any is.
    fn until_a_refusal_is_over(&self, now: tokio::time::Instant) -> Option<Duration> {
        self.refused
            .values()
            .map(|refusal| refusal.again_at.saturating_duration_since(now))
            .min()
    }

    /// Records that the runtime refused one binding's component, and when to offer it again.
    fn refuse(&mut self, broker: &Weak<Broker>, binding_id: BrokerBindingId, reason: &str) {
        let times = self
            .refused
            .get(&binding_id)
            .map_or(1, |refusal| refusal.times.saturating_add(1));
        let wait = REFUSAL_DELAY
            .saturating_mul(1 << (times - 1).min(10))
            .min(LONGEST_DELAY);
        self.refused.insert(
            binding_id,
            Refusal {
                again_at: tokio::time::Instant::now() + wait,
                times,
            },
        );
        report(
            broker,
            binding_id,
            ComponentState::Unavailable,
            Some(reason),
        );
    }

    /// Asks the daemon for the runtime and connects to it, reporting each step of it to the
    /// bindings that wait, and what stopped it to every binding that wants a component.
    async fn reach(
        &mut self,
        broker: &Weak<Broker>,
        waiting: &[&ComponentWant],
        wants: &[ComponentWant],
    ) -> Option<PluginClient> {
        for want in waiting {
            report(
                broker,
                want.binding_id,
                ComponentState::Pending,
                Some(ASKING),
            );
        }
        #[cfg(feature = "testing")]
        let began = link_trace::began(link_trace::Call::Ask, None, ASK_DEADLINE);
        let asked = self.ask().await;
        #[cfg(feature = "testing")]
        link_trace::ended(
            began,
            if asked.is_ok() {
                link_trace::Outcome::Answered
            } else {
                link_trace::Outcome::Failed
            },
        );
        let told = match asked {
            Ok(PluginRuntimeState::Running) => None,
            Ok(PluginRuntimeState::Unavailable(PluginRuntimeUnavailable {
                reason,
                retry_after_ms,
            })) => {
                // Never sooner than a second, so an answer that names no wait is not a loop.
                let told = Duration::from_millis(retry_after_ms.get())
                    .clamp(Duration::from_secs(1), LONGEST_DELAY);
                Some((reason, Some(told)))
            }
            Err(reason) => Some((reason, None)),
        };
        if told.is_none() {
            for want in waiting {
                report(
                    broker,
                    want.binding_id,
                    ComponentState::Pending,
                    Some(CONNECTING),
                );
            }
            #[cfg(feature = "testing")]
            let began = link_trace::began(
                link_trace::Call::Connect,
                None,
                kr_plugin_service::client::DEFAULT_DEADLINE,
            );
            let connected = PluginClient::connect(&self.request.environment).await;
            #[cfg(feature = "testing")]
            link_trace::ended(began, link_trace::Outcome::of(&connected));
            match connected {
                Ok(client) => return Some(client),
                Err(error) => {
                    self.stopped(
                        broker,
                        wants,
                        &format!("the plugin runtime could not be reached: {error}"),
                        None,
                    );
                    return None;
                }
            }
        }
        if let Some((reason, asked)) = told {
            self.stopped(broker, wants, &reason, asked);
        }
        None
    }

    /// Records that an attempt to reach the runtime failed: why, to every binding that wants a
    /// component, and how long to leave before the next, which is the daemon's figure where it
    /// gave one.
    fn stopped(
        &mut self,
        broker: &Weak<Broker>,
        wants: &[ComponentWant],
        reason: &str,
        asked: Option<Duration>,
    ) {
        for want in wants {
            report(
                broker,
                want.binding_id,
                ComponentState::Unavailable,
                Some(reason),
            );
        }
        self.last_reason = Some(reason.to_owned());
        self.pace.failed(tokio::time::Instant::now(), asked);
        #[cfg(feature = "testing")]
        link_trace::retry(self.pace.remaining(tokio::time::Instant::now()));
    }

    /// Waits until something may have changed: the broker's set, a notice from the runtime, the
    /// end of its connection, or the time the last attempt asked to wait.
    async fn wait(
        &mut self,
        broker: &Weak<Broker>,
        changes: &crate::broker::component::ComponentChanges,
        delay: Option<Duration>,
    ) {
        // Held for the wait by a reference of its own, so the notice that ends it can be handled
        // with `self` free while another task makes calls on the same connection.
        let client = self.client.clone();
        let event = {
            let timer = async {
                match delay {
                    Some(delay) => tokio::time::sleep(delay).await,
                    None => std::future::pending().await,
                }
            };
            let notice = async {
                match client.as_ref() {
                    // A document is read and dropped here, since nothing in the worker presents
                    // one, so the many a busy component draws do not each cost a pass of the link.
                    // What an instance has consumed goes to the lane, which judges a replay by it.
                    Some(client) => loop {
                        match client.delivery().await {
                            Some(Delivery::Consumed(ConsumedDelivered { report, .. })) => {
                                self.lane.consumed(
                                    BrokerBindingId::new(report.binding_id),
                                    Cursor {
                                        native: report.native,
                                        terminal: report.terminal,
                                        clean: report.clean,
                                    },
                                    report.restores,
                                );
                            }
                            #[cfg(feature = "testing")]
                            Some(Delivery::Notice(Delivered {
                                notice:
                                    Notice::Document {
                                        binding_id,
                                        document,
                                        ..
                                    },
                                ..
                            })) => self
                                .lane
                                .document_was_read(BrokerBindingId::new(binding_id), document),
                            #[cfg(not(feature = "testing"))]
                            Some(Delivery::Notice(Delivered {
                                notice: Notice::Document { .. },
                                ..
                            })) => {}
                            Some(Delivery::Notice(Delivered { notice, .. })) => break Some(notice),
                            None => break None,
                        }
                    },
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                () = changes.notified() => Event::Changed,
                () = self.lane.until_state_is_owed() => Event::Changed,
                () = timer => Event::Timer,
                notice = notice => Event::Notice(notice),
            }
        };
        match event {
            Event::Changed | Event::Timer => {}
            Event::Notice(None) => {
                #[cfg(feature = "testing")]
                link_trace::lost(link_trace::Why::Ended);
                self.lose(broker, "the plugin runtime ended its connection");
            }
            Event::Notice(Some(Notice::Disabled { binding_id, reason })) => {
                // The runtime has stopped running this component for good. The broker holds that
                // for the binding's life; the next pass sees it no longer wanted and unbinds it.
                // Its reason carries the last fault's words, which are withheld as a fault's are.
                let reason = if self.lane.words_withheld() {
                    "the plugin runtime disabled the component after repeated faults; its words \
                     are withheld for privacy mode"
                        .to_owned()
                } else {
                    reason
                };
                if let Some(broker) = broker.upgrade() {
                    broker.disable_rich(BrokerBindingId::new(binding_id), reason);
                }
            }
            // A call into the component faulted and the binding survived it: a person is told
            // which call and in whose words, and the third fault in a minute disables the binding.
            Event::Notice(Some(Notice::Fault {
                binding_id,
                call,
                detail,
                faults_in_window,
            })) => {
                // Decided by the connection the notice came on and never by when it was read: the
                // words may come from anything a component was handed, however long ago and
                // however many notices are waiting behind this one.
                let withheld = self.lane.words_withheld();
                // An instance that faulted may have lost what a replay gave it.
                self.end_replay(BrokerBindingId::new(binding_id));
                if let Some(broker) = broker.upgrade() {
                    broker.note_component(
                        BrokerBindingId::new(binding_id),
                        ComponentNote::Fault(FaultNote {
                            call: call.to_string(),
                            detail: (!withheld).then_some(detail),
                            faults_in_window,
                        }),
                    );
                }
            }
            // The runtime's own queue lost observations and asked its component for a fresh
            // snapshot. A document gap concerns a presentation nothing here reads.
            Event::Notice(Some(Notice::Gap {
                binding_id, events, ..
            })) if events > 0
                && self
                    .lane
                    .replay_of(BrokerBindingId::new(binding_id))
                    .is_some() =>
            {
                // The runtime's queue dropped events a replay was giving the component: the replay
                // does not hold, and what is told of it is its own words.
                self.end_replay(BrokerBindingId::new(binding_id));
            }
            Event::Notice(Some(Notice::Gap {
                binding_id,
                events,
                bytes,
                ..
            })) if events > 0 => {
                if let Some(broker) = broker.upgrade() {
                    broker.note_component(
                        BrokerBindingId::new(binding_id),
                        ComponentNote::Loss(format!(
                            "the plugin runtime's queue dropped {events} observations ({bytes} \
                             bytes) and asked the component for a fresh snapshot"
                        )),
                    );
                }
            }
            // A document nothing here reads.
            Event::Notice(Some(_)) => {}
        }
    }

    /// Makes a binding ready to be offered observations. Returns false where the runtime was lost
    /// on the way.
    ///
    /// A binding that has been ready before is a component that started again after the plugin
    /// runtime was lost: it holds nothing unless the lane holds a state for it that can be restored
    /// and replayed to (a session that can replay, the state taken under this package and this
    /// source generation, and no hole in the window above what it covers). Then the state is
    /// restored at the position it covers, and the binding is owed the replay of what the window
    /// holds above it (see [`crate::plugin_observation`]); a state the runtime does not take ends
    /// the attempt, and the binding is registered again from nothing. Any other binding that has
    /// been ready is made ready owed what the broker holds for it, which the pump gives it, and the
    /// requests nobody has interpreted are queued to be decoded by it. A binding that has not been
    /// ready before starts from the live point.
    ///
    /// `generation` is the source generation of the binding's instance as it stands now that the
    /// registration is made, which is not `want`'s when the instance moved while it was made, and
    /// `connection` is the one the registration was made on, and `number` the one the client minted
    /// for it.
    async fn make_ready(
        &mut self,
        broker: &Weak<Broker>,
        want: &ComponentWant,
        generation: u64,
        connection: u64,
        number: RegistrationNo,
    ) -> bool {
        let binding = want.binding_id;
        if !self.lane.has_been_ready(binding) {
            self.lane.set_ready(binding, connection, number);
            return true;
        }
        let restorable = if self.lane.is_capturing() {
            self.lane
                .restore_of(binding, want.package_digest, generation)
                .ok()
        } else {
            None
        };
        let (Some(restorable), Some(client)) = (restorable, self.client.clone()) else {
            let decoded = broker
                .upgrade()
                .map(|broker| broker.redecode(binding))
                .unwrap_or_default();
            self.lane.set_ready_for_rebuild(
                binding,
                connection,
                number,
                decoded.queued,
                decoded.full,
            );
            return true;
        };
        #[cfg(feature = "testing")]
        let began = link_trace::began(
            link_trace::Call::Restore,
            Some(binding),
            CALL_WAIT + kr_plugin_service::client::ROUND_TRIP_ALLOWANCE,
        );
        let restored = held_under(
            client
                .restore_through(
                    service_id(binding),
                    number,
                    restorable.state,
                    Some(Through {
                        native: restorable.native,
                        terminal: restorable.terminal,
                    }),
                    CALL_WAIT,
                )
                .await,
            number,
        );
        #[cfg(feature = "testing")]
        link_trace::ended(
            began,
            match &restored {
                Ok(called) if !called.answered() => link_trace::Outcome::Faulted,
                _ => link_trace::Outcome::of(&restored),
            },
        );
        match restored {
            Ok(called) if called.answered() && called.record == Some(RecordState::Set) => {
                let decoded = broker
                    .upgrade()
                    .map(|broker| broker.redecode(binding))
                    .unwrap_or_default();
                self.lane.set_ready_for_replay(
                    binding,
                    connection,
                    number,
                    decoded.queued,
                    decoded.full,
                );
                true
            }
            Err(ServiceError::Unavailable { detail }) => {
                #[cfg(feature = "testing")]
                link_trace::lost(link_trace::Why::Unavailable);
                self.lose(broker, &detail);
                false
            }
            // The runtime did not take the state or its position: the component it holds may
            // hold the state, and is replaced by one that holds nothing.
            Ok(_) | Err(_) => {
                self.lane.abandon_replay(binding, NotRestored::Refused);
                self.reset(broker, binding).await
            }
        }
    }

    /// Removes a binding's registration, so that the next pass registers it again as a component
    /// that holds nothing. Returns false where the runtime was lost on the way. What the lane holds
    /// of the binding stays: the restart's words are told when the component is given its baseline.
    async fn reset(&mut self, broker: &Weak<Broker>, binding_id: BrokerBindingId) -> bool {
        let Some(client) = self.client.clone() else {
            self.registered.remove(&binding_id);
            return true;
        };
        #[cfg(feature = "testing")]
        let began = link_trace::began(
            link_trace::Call::Unbind,
            Some(binding_id),
            kr_plugin_service::client::DEFAULT_DEADLINE,
        );
        let unbound = client.unbind(service_id(binding_id)).await;
        #[cfg(feature = "testing")]
        link_trace::ended(began, link_trace::Outcome::of(&unbound));
        match unbound {
            Ok(_) | Err(ServiceError::Protocol { .. } | ServiceError::Disabled { .. }) => {
                self.registered.remove(&binding_id);
                self.told_facts.remove(&binding_id);
                true
            }
            Err(error) => {
                #[cfg(feature = "testing")]
                link_trace::lost(link_trace::Why::of(&error));
                self.lose(broker, &error.to_string());
                false
            }
        }
    }

    /// Ends the replay a binding is owed, where it is owed one: the component's state is not one the
    /// worker can vouch for any more.
    fn end_replay(&self, binding: BrokerBindingId) {
        if self.lane.replay_of(binding).is_some() {
            self.lane.abandon_replay(binding, NotRestored::Interrupted);
        }
    }

    /// Tells each registered binding's component what its bound execution is now, where that is
    /// not what it was last told.
    ///
    /// Read fresh from the broker's set each time round, so a change that came while a registration
    /// was under way is told by the pass that follows it. A revision that was not acknowledged is
    /// forgotten and told again, and one the runtime could not take for want of a connection is the
    /// runtime lost.
    async fn revise_facts(&mut self, broker: &Weak<Broker>, wants: &[ComponentWant]) {
        let Some(client) = self.client.clone() else {
            return;
        };
        for want in wants {
            if !self.registered.contains_key(&want.binding_id)
                || self.told_facts.get(&want.binding_id) == Some(&want.execution)
            {
                continue;
            }
            #[cfg(feature = "testing")]
            let began = link_trace::began(
                link_trace::Call::ReviseFacts,
                Some(want.binding_id),
                kr_plugin_service::client::DEFAULT_DEADLINE,
            );
            let revised = client
                .revise_facts(
                    service_id(want.binding_id),
                    &facts_of(want, kr_ipc::now_ms().get()),
                )
                .await;
            #[cfg(feature = "testing")]
            link_trace::ended(began, link_trace::Outcome::of(&revised));
            match revised {
                Ok(()) => {
                    self.told_facts
                        .insert(want.binding_id, want.execution.clone());
                }
                Err(ServiceError::Unavailable { detail }) => {
                    #[cfg(feature = "testing")]
                    link_trace::lost(link_trace::Why::Unavailable);
                    self.lose(broker, &detail);
                    return;
                }
                // Not taken, and not for the want of a runtime: told again by a later pass.
                Err(_) => {
                    self.told_facts.remove(&want.binding_id);
                }
            }
        }
    }

    /// Takes the state of the binding that is due it, and asks the runtime what it is doing when it
    /// is time. Says how long to leave before either is due again.
    async fn keep_up(
        &mut self,
        broker: &Weak<Broker>,
        wants: &[ComponentWant],
    ) -> Option<Duration> {
        let client = self.client.clone()?;
        if self.registered.is_empty() {
            self.health_due = None;
            return None;
        }
        let now = tokio::time::Instant::now();
        let due = *self.health_due.get_or_insert(now + HEALTH_EVERY);
        if now >= due {
            self.health_due = Some(now + HEALTH_EVERY);
            #[cfg(feature = "testing")]
            let began = link_trace::began(
                link_trace::Call::Health,
                None,
                kr_plugin_service::client::DEFAULT_DEADLINE,
            );
            let health = client.health().await;
            #[cfg(feature = "testing")]
            link_trace::ended(began, link_trace::Outcome::of(&health));
            match health {
                Ok(_) => {
                    self.health_failures = 0;
                    if !self.unbind_abandoned(broker).await {
                        return Some(self.pace.remaining(tokio::time::Instant::now()));
                    }
                }
                Err(ServiceError::Unavailable { detail }) => {
                    #[cfg(feature = "testing")]
                    link_trace::lost(link_trace::Why::Unavailable);
                    self.lose(broker, &detail);
                    return Some(self.pace.remaining(tokio::time::Instant::now()));
                }
                Err(_) => {
                    self.health_failures = self.health_failures.saturating_add(1);
                    if self.health_failures >= HEALTH_FAILURES {
                        #[cfg(feature = "testing")]
                        link_trace::lost(link_trace::Why::StoppedAnswering);
                        self.lose(broker, "the plugin runtime stopped answering");
                        return Some(self.pace.remaining(tokio::time::Instant::now()));
                    }
                }
            }
        }
        // One binding's state at a time; the next is taken on the next pass.
        let now = tokio::time::Instant::now();
        let epoch = self.lane.privacy_epoch();
        let due = self
            .lane
            .checkpoint_due(now)
            .into_iter()
            .find_map(|binding| {
                self.registered
                    .get(&binding)
                    .copied()
                    .map(|held| (binding, held))
            });
        // Privacy mode may have come on between the choice and the call, and then nothing is asked.
        if let Some((binding, held)) =
            due.filter(|_| !self.lane.is_private() && self.lane.privacy_epoch() == epoch)
        {
            self.lane.checkpoint_attempted(binding, now);
            let want = wants.iter().find(|want| want.binding_id == binding);
            let Registered { generation, number } = held;
            #[cfg(feature = "testing")]
            let began = link_trace::began(
                link_trace::Call::Checkpoint,
                Some(binding),
                CALL_WAIT + kr_plugin_service::client::ROUND_TRIP_ALLOWANCE,
            );
            let checkpointed = held_under(
                client
                    .checkpoint(service_id(binding), number, CALL_WAIT)
                    .await,
                number,
            );
            #[cfg(feature = "testing")]
            link_trace::ended(
                began,
                match &checkpointed {
                    Ok(called) if !called.answered() => link_trace::Outcome::Faulted,
                    _ => link_trace::Outcome::of(&checkpointed),
                },
            );
            match checkpointed {
                Ok(called) => {
                    // A state with no position says nothing the worker can replay from.
                    if let (Some(state), Some(consumed), Some(want)) =
                        (called.state, called.consumed, want)
                    {
                        self.lane.hold(
                            binding,
                            Held {
                                package_digest: want.package_digest,
                                generation,
                                state,
                                cursor: Cursor {
                                    native: consumed.native,
                                    terminal: consumed.terminal,
                                    clean: consumed.clean,
                                },
                            },
                            epoch,
                        );
                    }
                }
                Err(ServiceError::Unavailable { detail }) => {
                    #[cfg(feature = "testing")]
                    link_trace::lost(link_trace::Why::Unavailable);
                    self.lose(broker, &detail);
                    return Some(self.pace.remaining(tokio::time::Instant::now()));
                }
                // The registration the state was asked for has ended: nothing was written for it
                // and the state of a registration that follows is asked for in its turn.
                Err(ServiceError::RegistrationEnded) => {}
                Err(_) => {}
            }
        }
        let now = tokio::time::Instant::now();
        let health = self
            .health_due
            .map_or(HEALTH_EVERY, |due| due.saturating_duration_since(now));
        Some(
            self.lane
                .next_checkpoint(now)
                .map_or(health, |checkpoint| checkpoint.min(health)),
        )
    }

    /// Records that the runtime is gone: every registration on it with it.
    fn lose(&mut self, broker: &Weak<Broker>, reason: &str) {
        // Nothing is offered to a binding the runtime no longer holds.
        self.lane.all_not_ready();
        self.told_facts.clear();
        self.health_due = None;
        self.health_failures = 0;
        for binding_id in std::mem::take(&mut self.registered).into_keys() {
            report(
                broker,
                binding_id,
                ComponentState::Unavailable,
                Some(reason),
            );
            if let Some(strong) = broker.upgrade() {
                strong.note_component(binding_id, ComponentNote::Clear);
            }
        }
        self.refused.clear();
        self.hold(broker, None);
        self.last_reason = Some(reason.to_owned());
        self.pace.lost(tokio::time::Instant::now());
        #[cfg(feature = "testing")]
        link_trace::retry(self.pace.remaining(tokio::time::Instant::now()));
    }

    /// Keeps the connection to the runtime, or lets it go, and tells the broker, which asks
    /// components to prepare actions over it.
    fn hold(&mut self, broker: &Weak<Broker>, client: Option<Arc<PluginClient>>) {
        // Registrations belong to the connection they were made on.
        self.abandoned.clear();
        if let Some(client) = &client {
            // Before anything is registered on it, so that its notices are judged by privacy mode
            // from the start of the connection.
            self.lane.began_connection();
            // Whether this session can replay decides whether the lane records anything for it.
            self.lane.session_changed(
                client.protocol() == kr_plugin_service::protocol::HostProtocol::V4,
            );
        }
        if let Some(broker) = broker.upgrade() {
            broker.component_calls().set(client.clone());
        }
        self.client = client;
    }

    /// One request to the control daemon's rendezvous endpoint, and its answer.
    async fn ask(&self) -> Result<PluginRuntimeState, String> {
        let wanted = ControlFrame::PluginRuntimeWanted(PluginRuntimeWanted {
            session_id: self.request.session_id,
        });
        match crate::daemon_link::exchange(&self.request.rendezvous, wanted, ASK_DEADLINE).await {
            Ok(ControlFrame::PluginRuntimeState(state)) => Ok(state),
            Ok(_) => Err(
                "the control daemon could not be asked: the control daemon answered with \
                 something else"
                    .to_owned(),
            ),
            Err(why) => Err(format!("the control daemon could not be asked: {why}")),
        }
    }
}

/// Tells the broker where one binding's component stands, if the broker is still there.
fn report(
    broker: &Weak<Broker>,
    binding_id: BrokerBindingId,
    state: ComponentState,
    reason: Option<&str>,
) {
    #[cfg(feature = "testing")]
    link_trace::reported(binding_id, state, reason);
    if let Some(broker) = broker.upgrade() {
        broker.set_component_state(binding_id, state, reason);
    }
}

/// The source generation of a binding's instance as the broker has it now, or the one `want` read
/// where the binding is not wanted any more.
fn generation_now(broker: &Weak<Broker>, want: &ComponentWant) -> u64 {
    broker
        .upgrade()
        .and_then(|broker| {
            broker
                .component_wants()
                .into_iter()
                .find(|current| current.binding_id == want.binding_id)
        })
        .map_or(want.generation, |current| current.generation)
}

/// Which code the runtime is asked to run: the package, its release, the generation of its
/// repository the admissions carried and its exact bytes.
fn identity_of(want: &ComponentWant) -> Result<PluginIdentity, String> {
    let version = PackageVersion::parse(&want.version).map_err(|error| {
        format!(
            "the release's version {:?} is not one the plugin runtime is told: {error}",
            want.version
        )
    })?;
    Ok(PluginIdentity::new(
        want.plugin_id.clone(),
        version,
        PayloadDigest::from_bytes(*want.package_digest.as_bytes()),
        RepositoryGeneration::new(want.repository_generation.get()),
    ))
}

/// What a component may read about its binding: the instance's execution as the broker holds it at
/// `at_ms`, which is when it is told.
///
/// A turn that is running is `running`, and everything else is `idle`: the broker has no notion of
/// an execution awaiting a person. The rights the current actor holds are not the worker's to say,
/// since a document is drawn once for everyone who reads it.
fn facts_of(want: &ComponentWant, at_ms: u64) -> BindingFacts {
    BindingFacts {
        plugin_id: want.plugin_id.to_string(),
        binding_revision: want.execution.revision,
        activity: if want.execution.turn_id.is_some() {
            BindingActivity::Running
        } else {
            BindingActivity::Idle
        },
        thread_id: want.execution.thread_id.clone(),
        turn_id: want.execution.turn_id.clone(),
        updated_at_ms: at_ms,
        held_rights: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(base: tokio::time::Instant, millis: u64) -> tokio::time::Instant {
        base + Duration::from_millis(millis)
    }

    #[test]
    fn the_first_loss_of_a_run_is_tried_again_at_once_and_the_next_ones_wait_longer() {
        let base = tokio::time::Instant::now();
        let mut pace = Pacing::default();
        pace.connected(base);
        pace.lost(at(base, 10));
        assert_eq!(pace.held(at(base, 10)), None);
        // A second loss soon after the first is not the first of a run.
        pace.connected(at(base, 20));
        pace.lost(at(base, 30));
        assert_eq!(pace.held(at(base, 30)), Some(Duration::from_millis(500)));
        pace.connected(at(base, 40));
        pace.lost(at(base, 50));
        assert_eq!(pace.held(at(base, 50)), Some(Duration::from_millis(1_000)));
    }

    #[test]
    fn a_connection_that_lasted_makes_its_loss_the_first_of_a_new_run() {
        let base = tokio::time::Instant::now();
        let mut pace = Pacing::default();
        for step in 0..4 {
            pace.connected(at(base, step));
            pace.lost(at(base, step));
        }
        assert!(pace.held(at(base, 3)).is_some());
        pace.connected(at(base, 10));
        pace.lost(at(base, 10) + STEADY);
        assert_eq!(pace.held(at(base, 10) + STEADY), None);
    }

    #[test]
    fn a_wait_the_daemon_asked_for_holds_however_often_the_link_is_woken() {
        let base = tokio::time::Instant::now();
        let mut pace = Pacing::default();
        pace.failed(base, Some(Duration::from_secs(300)));
        // Woken for another reason a minute later, or four minutes, it is still held, for what is
        // left of the daemon's figure.
        assert_eq!(
            pace.held(base + Duration::from_secs(60)),
            Some(Duration::from_secs(240))
        );
        assert_eq!(
            pace.held(base + Duration::from_secs(240)),
            Some(Duration::from_secs(60))
        );
        assert_eq!(pace.held(base + Duration::from_secs(300)), None);
    }

    #[test]
    fn a_runtime_nothing_wants_any_more_is_forgotten_with_its_failures() {
        let base = tokio::time::Instant::now();
        let mut pace = Pacing::default();
        pace.failed(base, Some(Duration::from_secs(300)));
        pace.idle();
        assert_eq!(pace.held(base), None);
        // And the first failure after is the first of a new run, tried again at once.
        pace.failed(base, None);
        assert_eq!(pace.held(base), None);
    }
}
