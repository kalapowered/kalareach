//! The components this broker's bindings ship, and where each stands in the plugin runtime.
//!
//! A binding is made from a package the control daemon admitted, and a package may ship a
//! component. The broker does not run it, and does not talk to the plugin runtime: it keeps what
//! the runtime link needs in order to, and what the link learned. Both are small.
//!
//! * **What is wanted.** Each live binding whose package ships a component, with the location,
//!   digest and size the admissions named when the binding was made. They are pinned there: a
//!   binding stays on the release it was made on after an upgrade, and the component it registers
//!   is that release's, not the installed one's. A binding whose rich capabilities are disabled, or
//!   which is due to end, is not wanted, so the link unbinds it and the runtime's instance goes.
//! * **Where each stands.** The state the link last reported for a binding. It is not the
//!   binding's: it says nothing about its grants, its trust or its faults, and a runtime that is
//!   lost changes it for every binding at once without touching anything the broker decides.
//!
//! The link reads the first with [`Broker::component_wants`], reports the second with
//! [`Broker::set_component_state`], and waits on [`Broker::component_changes`] for the set to move.
//! It holds nothing of the broker's across a call to the runtime.

use std::sync::Arc;

use kr_plugin_sdk::plugin::{PayloadRole, PluginManifest};
use kr_protocol::admission::{AdmittedComponent, ComponentReport, ComponentState};
use kr_protocol::ids::{BrokerBindingId, PluginId};
use kr_protocol::limits::MAX_REPORT_DETAIL_BYTES;
use kr_protocol::metrics::{Adapter, MetricOutcome};
use kr_protocol::scalars::{Digest256, Nullable};

use super::decoding::NotDecoded;
use super::encode::NotEncoded;
use super::{Binding, Broker, BrokerState};

/// The component a binding's package ships, as the admissions named it when the binding was made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoundComponent {
    /// Where the component is, below the directory that holds every repository's store, with `/`
    /// between its parts.
    pub path: String,
    /// The component's digest.
    pub digest: Digest256,
    /// Its exact size.
    pub bytes: u64,
    /// Why this broker will not register it, where the admissions and the package's own manifest
    /// do not name the same component.
    pub refusal: Option<String>,
}

/// One binding whose component the plugin runtime is wanted for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComponentWant {
    /// The binding.
    pub binding_id: BrokerBindingId,
    /// The package.
    pub plugin_id: PluginId,
    /// The release's version.
    pub version: String,
    /// The exact package hash the binding holds.
    pub package_digest: Digest256,
    /// The generation of the package's repository the admissions carried when the binding was made.
    pub repository_generation: kr_protocol::ids::RepositoryGeneration,
    /// The program the binding recognises.
    pub executable: String,
    /// The component, as pinned.
    pub component: BoundComponent,
    /// Which streams the binding's installation lets its component be offered.
    pub streams: super::binder::Streams,
    /// Whether the binding holds the `Observation` grant, without which it is offered nothing.
    pub observing: bool,
    /// The generation of the instance's source: a new execution of the instance advances it. State
    /// held for a component is restored only into the generation it was taken in.
    pub generation: u64,
    /// What the instance's bound execution is, as a component is told it.
    pub execution: Execution,
}

/// What a component is told about the execution its binding is bound to: the instance's binding
/// revision, the conversation it has selected, and the turn it is running.
///
/// The broker knows no more than this of what the execution is doing, so a component is told it is
/// running while a turn is and idle otherwise, and is never told it awaits a person.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Execution {
    /// The instance's binding revision.
    pub revision: u64,
    /// The conversation the instance has selected, where it has one.
    pub thread_id: Option<String>,
    /// The turn the instance is running, where it is running one.
    pub turn_id: Option<String>,
}

/// What a person is told about a binding's component beyond where it stands.
///
/// Each is the latest of its kind, set by the link or the pump, and a `Registered` binding's report
/// carries them as its reason: how its component was obtained, what its view has missed, and the
/// last time it faulted.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ComponentNotes {
    /// How the registration obtained the component and how long that took.
    pub registration: Option<String>,
    /// That the component started again after the plugin runtime was lost, and what the worker gave
    /// it and passed over then.
    pub recovery: Option<String>,
    /// What the component has missed.
    pub loss: Option<String>,
    /// The last time a call into it faulted.
    pub fault: Option<FaultNote>,
    /// The requests it was not asked to decode, or whose decoding was not taken.
    pub decoding: Option<DecodingNote>,
    /// The answers it was not asked to write, or whose bytes were not taken.
    pub encoding: Option<EncodingNote>,
}

/// The requests a binding's component did not turn into approvals, as a person is told of them:
/// how many, and why the last was not. Never a word the component chose.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodingNote {
    /// How many requests were not decoded since the binding was registered.
    pub count: u64,
    /// Why the last was not.
    pub last: NotDecoded,
}

impl DecodingNote {
    fn text(self) -> String {
        format!(
            "{} request{} not decoded; the last: {}",
            self.count,
            if self.count == 1 { " was" } else { "s were" },
            self.last.words()
        )
    }
}

/// The answers a binding's component did not write, as a person is told of them: how many, and
/// why the last was not. Never a word the component chose.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EncodingNote {
    /// How many answers were not written since the binding was registered.
    pub count: u64,
    /// Why the last was not.
    pub last: NotEncoded,
}

impl EncodingNote {
    fn text(self) -> String {
        format!(
            "{} answer{} not written; the last: {}",
            self.count,
            if self.count == 1 { " was" } else { "s were" },
            self.last.words()
        )
    }
}

/// A fault in a call into a component, as the runtime reported it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FaultNote {
    /// Which call faulted.
    pub call: String,
    /// The runtime's words, which the component chose in part. None where the fault came to the
    /// worker in or after privacy mode: those words are never kept.
    pub detail: Option<String>,
    /// How many faults the binding has had in the last minute.
    pub faults_in_window: u32,
}

impl FaultNote {
    fn text(&self, private: bool) -> String {
        let detail = self.detail.as_deref().filter(|_| !private);
        match detail {
            // What a component says in a fault can be made of what it was offered, so while privacy
            // mode is on, and for a fault that may have happened in it, only the metadata is told.
            None => format!(
                "last fault, in {} ({} in the last minute); the runtime's words are withheld for \
                 privacy mode",
                self.call, self.faults_in_window
            ),
            Some(detail) => format!(
                "last fault, in {}: {} ({} in the last minute)",
                self.call, detail, self.faults_in_window
            ),
        }
    }
}

impl ComponentNotes {
    /// Records that the component started again and what the worker gave it and passed over then.
    /// It holds nothing of what an earlier one missed, so that is no longer told.
    fn started_again(&mut self, text: String) {
        self.loss = None;
        self.recovery = Some(text);
    }

    fn text(&self, private: bool) -> Option<String> {
        let fault = self.fault.as_ref().map(|fault| fault.text(private));
        let decoding = self.decoding.map(DecodingNote::text);
        let encoding = self.encoding.map(EncodingNote::text);
        let parts: Vec<&str> = [
            self.registration.as_deref(),
            self.recovery.as_deref(),
            self.loss.as_deref(),
            fault.as_deref(),
            decoding.as_deref(),
            encoding.as_deref(),
        ]
        .into_iter()
        .flatten()
        .collect();
        (!parts.is_empty()).then(|| parts.join("; "))
    }
}

/// Which of a binding's notes is being set.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ComponentNote {
    /// How the registration obtained the component.
    Registration(String),
    /// That the component started again after the plugin runtime was lost, and what the worker gave
    /// it and passed over then.
    Recovery(String),
    /// What the component has missed.
    Loss(String),
    /// A fault in a call into the component.
    Fault(FaultNote),
    /// A request that was not decoded.
    Decoding(NotDecoded),
    /// An answer that was not written.
    Encoding(NotEncoded),
    /// None of them: the binding is registered again, or gone.
    Clear,
}

/// Reads the component a package ships from the admission and from the package's own manifest, and
/// keeps it only where they agree.
///
/// The admission names where the component is; the manifest, which this worker read and checked
/// itself, names what it is. A binding whose two disagree is bound with a refusal rather than
/// without a component, so the disagreement is reported and not silent.
pub(super) fn bound_component(
    admitted: Option<&AdmittedComponent>,
    manifest: &PluginManifest,
) -> Option<BoundComponent> {
    let declared = manifest.payload(PayloadRole::Component);
    match (admitted, declared) {
        (None, None) => None,
        (Some(admitted), Some(declared))
            if admitted.digest == Digest256::from_bytes(*declared.digest.as_bytes())
                && admitted.bytes.get() == declared.size_bytes.get() =>
        {
            Some(BoundComponent {
                path: admitted.path.clone(),
                digest: admitted.digest,
                bytes: admitted.bytes.get(),
                refusal: None,
            })
        }
        (Some(admitted), _) => Some(BoundComponent {
            path: admitted.path.clone(),
            digest: admitted.digest,
            bytes: admitted.bytes.get(),
            refusal: Some(
                "the admissions name a component that is not the one the package's own manifest \
                 declares"
                    .to_owned(),
            ),
        }),
        (None, Some(declared)) => Some(BoundComponent {
            path: String::new(),
            digest: Digest256::from_bytes(*declared.digest.as_bytes()),
            bytes: declared.size_bytes.get(),
            refusal: Some(
                "the package's manifest declares a component and the admissions name none"
                    .to_owned(),
            ),
        }),
    }
}

/// Cuts `text` to the bound a report carries, at a character boundary.
fn cut(text: &str) -> (String, bool) {
    if text.len() <= MAX_REPORT_DETAIL_BYTES {
        return (text.to_owned(), false);
    }
    let mut end = MAX_REPORT_DETAIL_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_owned(), true)
}

/// What a binding is reported as doing until the link to the plugin runtime has reported anything of
/// it: the link reaches each binding in its turn, after the call it is making for another.
const WAITING_FOR_THE_LINK: &str = "waiting for the link to the plugin runtime";

/// What the report of a binding's component says, from what the broker holds of it.
pub(super) fn report_of(
    binding: &Binding,
    reported: Option<&(ComponentState, Option<String>)>,
    notes: Option<&ComponentNotes>,
    private: bool,
) -> Option<ComponentReport> {
    let component = binding.component.as_ref()?;
    let noted = notes.and_then(|notes| notes.text(private));
    let (state, reason) = if let Some(refusal) = component.refusal.as_ref() {
        (ComponentState::Unavailable, Some(refusal.clone()))
    } else if let Some(why) = binding.rich_disabled.as_ref() {
        (ComponentState::Disabled, Some(why.clone()))
    } else {
        match reported {
            // A registered component has no reason of its own; what a person is told is what the
            // worker has noted of it.
            Some((ComponentState::Registered, reason)) => (
                ComponentState::Registered,
                [reason.clone(), noted]
                    .into_iter()
                    .flatten()
                    .reduce(|first, second| format!("{first}; {second}")),
            ),
            Some((state, reason)) => (*state, reason.clone()),
            None => (
                ComponentState::Pending,
                Some(WAITING_FOR_THE_LINK.to_owned()),
            ),
        }
    };
    let (reason, reason_cut) = match reason.as_deref().map(cut) {
        Some((text, was_cut)) => (Nullable::some(text), was_cut),
        None => (Nullable::null(), false),
    };
    Some(ComponentReport {
        state,
        reason,
        reason_cut,
    })
}

/// What is woken when the set of bindings a component is wanted for, or what a component is told,
/// may have changed.
///
/// Two tasks look again: the link, which registers and feeds the components, and the task that
/// asks components to decode, whose queue holds requests that wait for a binding which may since
/// have gone. Every change wakes both, so a request cannot keep its place in the queue for a
/// binding that has left, however the binding left.
#[derive(Debug)]
pub struct ComponentChanges {
    link: tokio::sync::Notify,
    decoding: Arc<crate::broker::decoding::DecodeQueue>,
    /// How many changes there have been, for a task that must notice one while it waits for
    /// something else, and so cannot take the wake the link waits for.
    count: tokio::sync::watch::Sender<u64>,
}

impl ComponentChanges {
    pub(super) fn new(decoding: Arc<crate::broker::decoding::DecodeQueue>) -> Self {
        Self {
            link: tokio::sync::Notify::new(),
            decoding,
            count: tokio::sync::watch::channel(0).0,
        }
    }

    /// Wakes the link and the task that decodes. A wake is kept until it is waited for.
    pub fn notify_one(&self) {
        self.link.notify_one();
        self.decoding.wake();
        self.count.send_modify(|count| *count += 1);
    }

    /// Waits for a change, as the link does.
    pub async fn notified(&self) {
        self.link.notified().await;
    }

    /// Follows the changes from now on, without taking the wake [`Self::notified`] waits for: a
    /// change made after this is returned is one that [`watch::Receiver::changed`] reports.
    ///
    /// [`watch::Receiver::changed`]: tokio::sync::watch::Receiver::changed
    #[must_use]
    pub fn follow(&self) -> tokio::sync::watch::Receiver<u64> {
        self.count.subscribe()
    }
}

impl Binding {
    /// Returns true when the plugin runtime is wanted for this binding's component: its rich
    /// capabilities are not disabled, it is not due to end, and a component could be established
    /// for it.
    fn wants_a_component(&self) -> bool {
        self.rich_disabled.is_none()
            && !self.ending
            && self
                .component
                .as_ref()
                .is_some_and(|component| component.refusal.is_none())
            && self.release.is_some()
            && self.repository_generation.is_some()
    }
}

impl BrokerState {
    /// Records one thing a person is told about a binding's component, under the broker's lock. A
    /// binding the broker no longer holds is ignored.
    pub(crate) fn note_component_in(&mut self, binding_id: BrokerBindingId, note: ComponentNote) {
        if !self.bindings.contains_key(&binding_id) {
            return;
        }
        let notes = self.component_notes.entry(binding_id).or_default();
        match note {
            ComponentNote::Registration(text) => notes.registration = Some(text),
            ComponentNote::Recovery(text) => notes.started_again(text),
            ComponentNote::Loss(text) => notes.loss = Some(text),
            ComponentNote::Fault(text) => notes.fault = Some(text),
            ComponentNote::Decoding(last) => {
                let count = notes
                    .decoding
                    .map_or(0, |held| held.count)
                    .saturating_add(1);
                notes.decoding = Some(DecodingNote { count, last });
            }
            ComponentNote::Encoding(last) => {
                let count = notes
                    .encoding
                    .map_or(0, |held| held.count)
                    .saturating_add(1);
                notes.encoding = Some(EncodingNote { count, last });
            }
            ComponentNote::Clear => {
                self.component_notes.remove(&binding_id);
            }
        }
    }
}

impl Broker {
    /// Returns what is woken whenever the set of bindings the plugin runtime is wanted for may
    /// have changed: a binding made, forgotten, disabled or due to end.
    ///
    /// A wake that finds nothing changed costs a look at [`Self::component_wants`], and a change
    /// is never missed: the wake is kept until it is waited for.
    #[must_use]
    pub fn component_changes(&self) -> Arc<ComponentChanges> {
        Arc::clone(&self.state().component_changes)
    }

    /// Returns every live binding whose component the plugin runtime is wanted for, with the
    /// component as the binding pinned it.
    ///
    /// A binding with its rich capabilities disabled, or due to end, is not here, and neither is one
    /// whose component could not be established.
    #[must_use]
    pub fn component_wants(&self) -> Vec<ComponentWant> {
        let state = self.state();
        state
            .bindings
            .values()
            .filter(|binding| binding.wants_a_component())
            .filter_map(|binding| {
                let component = binding.component.as_ref()?;
                let release = binding.release.as_ref()?;
                Some(ComponentWant {
                    binding_id: binding.binding_id,
                    plugin_id: binding.plugin_id.clone(),
                    version: release.version.clone(),
                    package_digest: binding.package_digest,
                    repository_generation: binding.repository_generation?,
                    executable: binding
                        .executable
                        .as_ref()
                        .map_or_else(String::new, |executable| executable.path.clone()),
                    component: component.clone(),
                    streams: binding.streams,
                    observing: binding
                        .grants
                        .holds(kr_protocol::broker::BrokerGrant::Observation),
                    generation: state
                        .instances
                        .get(&binding.application_instance_id)
                        .map_or(0, |instance| instance.source_generation.get()),
                    execution: state
                        .instances
                        .get(&binding.application_instance_id)
                        .map_or_else(
                            || Execution {
                                revision: 1,
                                thread_id: None,
                                turn_id: None,
                            },
                            |instance| Execution {
                                revision: instance.binding_revision.get(),
                                thread_id: instance
                                    .thread_id
                                    .as_ref()
                                    .map(|thread| thread.as_str().to_owned()),
                                turn_id: instance
                                    .turn_id
                                    .as_ref()
                                    .map(|turn| turn.as_str().to_owned()),
                            },
                        ),
                })
            })
            .collect()
    }

    /// Returns true while the plugin runtime is wanted for this binding's component, which is while
    /// [`Self::component_wants`] holds it.
    #[must_use]
    pub fn component_wanted(&self, binding_id: BrokerBindingId) -> bool {
        self.state()
            .bindings
            .get(&binding_id)
            .is_some_and(Binding::wants_a_component)
    }

    /// Records where the plugin runtime has the component of one binding.
    ///
    /// A binding the broker no longer holds is ignored: the link learns of it with the next set it
    /// reads, and a report that arrives after the binding went is about nothing.
    pub fn set_component_state(
        &self,
        binding_id: BrokerBindingId,
        state: ComponentState,
        reason: Option<&str>,
    ) {
        let mut held = self.state();
        let Some(binding) = held.bindings.get(&binding_id) else {
            drop(held);
            // A request waiting for the component of a binding that went may now be given up on.
            self.decoding.wake();
            return;
        };
        let package = binding.plugin_id.clone();
        held.component_states
            .insert(binding_id, (state, reason.map(str::to_owned)));
        // The runtime asks again after each refusal, and each asking reports a step on the way
        // (asking, connecting, registering) before it reports the failure again. What is counted
        // is the component's failure, once, from the first report of it until the component runs.
        let began_failing = match state {
            ComponentState::Unavailable => held.failing_components.insert(binding_id),
            ComponentState::Registered => {
                held.failing_components.remove(&binding_id);
                false
            }
            ComponentState::Pending | ComponentState::Disabled => false,
        };
        drop(held);
        if began_failing {
            self.component_failed(&package);
        }
        // A request waiting for this component's registration may now be asked, or given up on.
        self.decoding.wake();
    }

    /// Counts the failure of a component of `package`, where the package is a bundled adapter.
    pub(super) fn component_failed(&self, package: &PluginId) {
        if let Some(adapter) = Adapter::of_package(package.as_str()) {
            self.adapter_failed(adapter, MetricOutcome::Unavailable);
        }
    }

    /// Records one thing a person is told about a binding's component. A binding the broker no
    /// longer holds is ignored, as in [`Self::set_component_state`].
    pub fn note_component(&self, binding_id: BrokerBindingId, note: ComponentNote) {
        self.state().note_component_in(binding_id, note);
    }

    /// Counts one failure of a bundled adapter, for the metrics this host reports about itself.
    pub(crate) fn adapter_failed(&self, adapter: Adapter, outcome: MetricOutcome) {
        self.adapter_failures.adapter_failed(adapter, outcome);
    }

    /// Returns what this broker has counted of the host's own metrics.
    #[must_use]
    pub fn metrics(&self) -> kr_protocol::metrics::MetricsReport {
        self.adapter_failures.report()
    }
}

#[cfg(feature = "testing")]
impl Broker {
    /// Gives a binding made from a test's own descriptor the release, the repository generation,
    /// the program and the component that a binding made from admissions has, so that the plugin
    /// runtime is wanted for it and the link registers it.
    ///
    /// # Errors
    ///
    /// Returns [`super::BrokerError::UnknownSubject`] when this broker holds no such binding.
    pub fn ship_component(
        &self,
        binding_id: BrokerBindingId,
        release: kr_protocol::admission::LiveRelease,
        repository_generation: kr_protocol::ids::RepositoryGeneration,
        executable: crate::broker::ledger::BoundExecutable,
        component: BoundComponent,
    ) -> super::Result<()> {
        let mut state = self.state();
        let binding = state
            .bindings
            .get_mut(&binding_id)
            .ok_or_else(|| super::unknown_binding(binding_id))?;
        binding.release = Some(release);
        binding.repository_generation = Some(repository_generation);
        binding.executable = Some(executable);
        binding.component = Some(component);
        state.component_states.remove(&binding_id);
        state.component_notes.remove(&binding_id);
        state.component_changes.notify_one();
        Ok(())
    }

    /// Gives a binding made from a test's own descriptor the streams an installation's capabilities
    /// give a binding made from admissions.
    ///
    /// # Errors
    ///
    /// Returns [`super::BrokerError::UnknownSubject`] when this broker holds no such binding.
    pub fn grant_streams(
        &self,
        binding_id: BrokerBindingId,
        streams: super::binder::Streams,
    ) -> super::Result<()> {
        let mut state = self.state();
        state
            .bindings
            .get_mut(&binding_id)
            .ok_or_else(|| super::unknown_binding(binding_id))?
            .streams = streams;
        state.component_changes.notify_one();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::rebuild::Recovery;

    #[test]
    fn notes_are_told_in_the_order_the_component_lived_them() {
        let notes = ComponentNotes {
            registration: Some("compiled in 12 ms".to_owned()),
            recovery: Some("started again".to_owned()),
            loss: Some("lost".to_owned()),
            fault: Some(FaultNote {
                call: "decode".to_owned(),
                detail: Some("trap".to_owned()),
                faults_in_window: 1,
            }),
            decoding: Some(DecodingNote {
                count: 2,
                last: NotDecoded::Declined,
            }),
            encoding: Some(EncodingNote {
                count: 3,
                last: NotEncoded::Declined,
            }),
        };
        assert_eq!(
            notes.text(false).as_deref(),
            Some(
                "compiled in 12 ms; started again; lost; last fault, in decode: trap (1 in the \
                 last minute); 2 requests were not decoded; the last: the component declined; 3 \
                 answers were not written; the last: the component declined"
            )
        );
    }

    #[test]
    fn a_component_that_started_again_is_not_told_as_missing_what_an_earlier_one_missed() {
        let mut notes = ComponentNotes {
            registration: Some("compiled in 12 ms".to_owned()),
            loss: Some("2 observations were dropped; a fresh snapshot was taken".to_owned()),
            ..ComponentNotes::default()
        };
        notes.started_again("started again".to_owned());
        assert_eq!(
            notes.text(false).as_deref(),
            Some("compiled in 12 ms; started again")
        );
    }

    /// What a long outage usually says leaves room for the notes before and after it. The longest
    /// form of the words is the next case.
    #[test]
    fn what_a_long_outage_says_does_not_cut_the_notes_that_follow_it() {
        let notes = ComponentNotes {
            registration: Some("loaded from the compiled-code cache in 120 ms".to_owned()),
            recovery: Some(Recovery::after_a_long_outage().words()),
            decoding: Some(DecodingNote {
                count: 999,
                last: NotDecoded::Failed,
            }),
            encoding: Some(EncodingNote {
                count: 999,
                last: NotEncoded::Failed,
            }),
            ..ComponentNotes::default()
        };
        let text = notes.text(false).expect("the notes say something");
        let (_, was_cut) = cut(&text);
        assert!(
            !was_cut,
            "{} bytes of {MAX_REPORT_DETAIL_BYTES}: {text}",
            text.len()
        );
    }

    /// The longest registration note: a count of milliseconds at its widest.
    fn the_longest_registration_note() -> String {
        format!("loaded from the compiled-code cache in {} ms", u64::MAX)
    }

    /// The longest form of the restart's words, a clause for every way a request is left out and
    /// every tally of what was passed over and dropped at `u64::MAX`, fits the report's bound with
    /// the longest registration note before it: nothing is cut and nothing is flagged.
    #[test]
    fn the_longest_form_of_the_restart_words_fits_the_bound_with_the_registration_note() {
        let words = Recovery::with_every_clause().words();
        let notes = ComponentNotes {
            registration: Some(the_longest_registration_note()),
            recovery: Some(words.clone()),
            ..ComponentNotes::default()
        };
        let text = notes.text(false).expect("the notes say something");
        assert!(text.ends_with(&words), "{text}");
        assert!(
            text.len() <= MAX_REPORT_DETAIL_BYTES,
            "{} bytes of {MAX_REPORT_DETAIL_BYTES}: {text}",
            text.len()
        );
        let (shown, was_cut) = cut(&text);
        assert!(!was_cut, "the longest form is cut: {text}");
        assert_eq!(shown, text);
    }

    /// Notes that pass the report's bound are cut from their last clauses, at a character boundary,
    /// with the cut flagged and no marker text added. The restart's own words come before the
    /// faults and the counts, so they are cut last.
    #[test]
    fn notes_that_pass_the_report_bound_are_cut_from_their_last_clauses_and_flagged() {
        // The longest restart words and the longest registration note leave a few bytes of the bound,
        // so it falls in the ASCII words of the clause after them. The words of a long outage leave
        // room for the runtime's text, which is where the bound is set to fall inside a character.
        let recovery = Recovery::after_a_long_outage().words();
        // The runtime's words come in any length and any script: two-byte characters here, set so
        // that the bound falls inside one.
        let whole_with = |recovery: &str, detail: String| {
            let notes = ComponentNotes {
                registration: Some(the_longest_registration_note()),
                recovery: Some(recovery.to_owned()),
                fault: Some(FaultNote {
                    call: "decode".to_owned(),
                    detail: Some(detail),
                    faults_in_window: 3,
                }),
                decoding: Some(DecodingNote {
                    count: 99_999,
                    last: NotDecoded::Failed,
                }),
                encoding: Some(EncodingNote {
                    count: 99_999,
                    last: NotEncoded::Failed,
                }),
                ..ComponentNotes::default()
            };
            notes.text(false).expect("the notes say something")
        };
        let mut whole = whole_with(&recovery, "é".repeat(600));
        if whole.is_char_boundary(MAX_REPORT_DETAIL_BYTES) {
            whole = whole_with(&recovery, format!("x{}", "é".repeat(600)));
        }
        assert!(
            !whole.is_char_boundary(MAX_REPORT_DETAIL_BYTES),
            "the bound falls inside a character"
        );

        let (shown, was_cut) = std::panic::catch_unwind(|| cut(&whole))
            .expect("a cut inside a character does not panic");
        assert!(was_cut, "the cut is flagged");
        assert!(
            shown.len() <= MAX_REPORT_DETAIL_BYTES,
            "{} bytes of {MAX_REPORT_DETAIL_BYTES}",
            shown.len()
        );
        assert!(
            whole.starts_with(&shown),
            "the cut text is a prefix of the whole, with no marker added"
        );
        assert!(
            shown.contains(&recovery),
            "the restart's words are cut last"
        );
        assert!(
            !shown.contains("answers were not written"),
            "the last clause goes first"
        );

        // The longest restart words are cut last too: they stay whole, and what follows them goes.
        let longest = Recovery::with_every_clause().words();
        let whole = whole_with(&longest, "é".repeat(600));
        let (shown, was_cut) = cut(&whole);
        assert!(was_cut, "the cut is flagged");
        assert!(
            shown.len() <= MAX_REPORT_DETAIL_BYTES && whole.starts_with(&shown),
            "{} bytes of {MAX_REPORT_DETAIL_BYTES}",
            shown.len()
        );
        assert!(
            shown.contains(&longest),
            "the restart's longest words are cut last"
        );

        let (at_the_bound, was_cut) = cut(&"a".repeat(MAX_REPORT_DETAIL_BYTES));
        assert!(!was_cut && at_the_bound.len() == MAX_REPORT_DETAIL_BYTES);
        let (over_the_bound, was_cut) = cut(&"a".repeat(MAX_REPORT_DETAIL_BYTES + 1));
        assert!(was_cut && over_the_bound.len() == MAX_REPORT_DETAIL_BYTES);
    }
}
