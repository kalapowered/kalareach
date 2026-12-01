//! What a client of `kr-plugin-host/4` writes and reads in the words the client already has, and
//! the book of registrations that both protocols are written against.
//!
//! The client's own vocabulary is that of `/3`. Over a `/4` connection each request is turned into
//! its `/4` frame as it is written, and each frame into the `/3` frame it comes to as it is read,
//! so everything above the connection reads the same answers and notices whichever protocol the
//! host speaks, and what the fourth protocol adds travels beside the frame of `/3`: the position a
//! checkpoint states and the record a restore leaves, the position a restore is given, the report
//! of what an instance consumed, and a fault's event and generation. The events a gap lost are
//! dropped. A notice that names a registration the host refused or removed is dropped
//! too, since it belongs to an attempt the host did not keep. A notice of a registration whose
//! answer has not been read is kept, since the host can write it before the answer, unless the
//! answer to a removal written since has been read. Once its answer is read, a notice is kept only if
//! the registration became the binding's.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use kr_protocol::scalars::Uuid;

use crate::notices::{Beyond, ConsumedReport};
use crate::protocol::{CallValue, Frame, Notice, Request, RequestBody, ResponseBody};
use crate::protocol4::{
    BindingRegistration4, CallValue4, Consumed, Frame4, Notice4, RecordState, Request4,
    RequestBody4, ResponseBody4, Through,
};

/// The next registration number. One counter for the life of the process: a registration of a
/// binding never repeats an earlier one, whichever connection made it, so what a connection
/// leaves behind when it ends can never be taken for a later registration's.
static NEXT_REGISTRATION: AtomicU64 = AtomicU64::new(1);

/// The number the client minted for one registration it wrote.
///
/// Each client request that is a recovery decision acts under the registration number that the
/// client minted: the decision was made about one registration, and the client writes the request
/// only while that registration is the binding's live one. A number has no default and cannot be
/// made outside the client: the only source of one is the registration a caller wrote, or, in a
/// test, [`RegistrationNo::for_tests`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RegistrationNo(u64);

impl RegistrationNo {
    /// A number a test names, for a request that no registration of the connection stands behind.
    #[cfg(feature = "testing")]
    #[must_use]
    pub const fn for_tests(number: u64) -> Self {
        Self(number)
    }

    /// The number as the fourth protocol carries it.
    pub(crate) const fn get(self) -> u64 {
        self.0
    }
}

/// What an answer decides about the registrations of a connection, in the words both protocols
/// share.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    /// The host registered the binding. `echoed` is the registration the answer names, where the
    /// protocol echoes one: the third protocol does not, so its answer is the registration of the
    /// request it answers.
    Registered { echoed: Option<u64> },
    /// A removal that the host answered, as removed or as refused.
    Removed,
    /// A restore that the host took in, with the record it set or left.
    RestoreTaken,
    /// Anything else.
    Other,
}

impl Verdict {
    fn of_four(body: &ResponseBody4) -> Self {
        match body {
            ResponseBody4::Registered { registration, .. } => Self::Registered {
                echoed: Some(*registration),
            },
            ResponseBody4::Unbound { .. } | ResponseBody4::Refused { .. } => Self::Removed,
            ResponseBody4::Called {
                record: Some(_), ..
            } => Self::RestoreTaken,
            _ => Self::Other,
        }
    }

    fn of_three(body: &ResponseBody) -> Self {
        match body {
            ResponseBody::Registered { .. } => Self::Registered { echoed: None },
            ResponseBody::Unbound { .. } | ResponseBody::Refused { .. } => Self::Removed,
            _ => Self::Other,
        }
    }
}

/// What the client knows of the registrations of one connection, settled by what the host answers.
///
/// A registration the client writes is not its binding's until the host answers it as registered:
/// the host refuses a second registration of a binding that has one and keeps the first, so a
/// number the client minted for the second attempt owns nothing. Each answer is read here, by the
/// request it answers, and the record of what it settled is removed with it.
///
/// The host answers in tasks of its own, so an answer can be read after the requests written later
/// than the one it answers. The order the client wrote the requests in decides what an answer
/// means: a removal ends every registration of its binding that was written before it, and an
/// answer never makes a registration the binding's once a removal, or a later registration that the
/// host answered as registered, has ended it. A removal can end them all because the host admits one
/// registration of a binding at a time, in preparation or live, and refuses any other as already
/// live: the removal takes out the one the host admitted.
#[derive(Debug, Default)]
pub(crate) struct Registrations(Mutex<Held>);

#[derive(Debug, Default)]
struct Held {
    /// The registration each binding runs under: the one the host answered as registered, until
    /// the answer to a removal of it.
    live: HashMap<Uuid, u64>,
    /// The registrations written whose answers have not been read, by the request that carries each.
    trying: HashMap<u64, Attempt>,
    /// The removals written whose answers have not been read, by the request that carries each.
    removing: HashMap<u64, Removal>,
    /// The number of the latest registration written, which orders every request against a removal.
    latest: u64,
    /// The restores written whose answers have not been read, by the request that carries each.
    restoring: HashMap<u64, Uuid>,
    /// How many restores the host has answered for each binding, in the order the answers were
    /// read.
    restores: HashMap<Uuid, u32>,
}

/// A registration written and not yet answered.
#[derive(Debug)]
struct Attempt {
    binding_id: Uuid,
    registration: u64,
    /// Whether a removal of the binding has been written since. The host removes the one
    /// registration of the binding that it admitted and refuses the others, so an answer to this one
    /// makes nothing the binding's.
    ended: bool,
}

/// A removal written and not yet answered.
#[derive(Debug)]
struct Removal {
    binding_id: Uuid,
    /// The latest registration number written when the removal was written: the removal ends the
    /// binding's registrations up to that number.
    through: u64,
}

impl Registrations {
    /// Gives the registration carried by request `request_id` a number it never had, and waits for
    /// the host's answer before it is the binding's.
    fn begin(&self, request_id: u64, binding_id: Uuid) -> RegistrationNo {
        let registration = NEXT_REGISTRATION.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut held) = self.0.lock() {
            held.latest = registration;
            held.trying.insert(
                request_id,
                Attempt {
                    binding_id,
                    registration,
                    ended: false,
                },
            );
        }
        RegistrationNo(registration)
    }

    /// Notes that request `request_id` asks the host to remove a binding. It ends every registration
    /// of the binding written so far for installing, whether or not its answer has been read; a
    /// registration the host already answered as registered stays the binding's until the removal's
    /// answer is read.
    fn removal(&self, request_id: u64, binding_id: Uuid) {
        if let Ok(mut held) = self.0.lock() {
            let through = held.latest;
            for attempt in held.trying.values_mut() {
                if attempt.binding_id == binding_id {
                    attempt.ended = true;
                }
            }
            held.removing.insert(
                request_id,
                Removal {
                    binding_id,
                    through,
                },
            );
        }
    }

    /// Notes that request `request_id` restores a binding's state.
    fn restore(&self, request_id: u64, binding_id: Uuid) {
        if let Ok(mut held) = self.0.lock() {
            held.restoring.insert(request_id, binding_id);
        }
    }

    /// How many restores the host has answered for the binding so far.
    fn restores_of(&self, binding_id: Uuid) -> u32 {
        self.0
            .lock()
            .ok()
            .and_then(|held| held.restores.get(&binding_id).copied())
            .unwrap_or(0)
    }

    /// Settles what the host's answer to request `reply_to` decides about registrations.
    ///
    /// A registration answered as registered is the binding's, unless a removal written after it
    /// has ended it or a later registration is already the binding's. Any other answer to it leaves
    /// the binding as it was, so a refused duplicate keeps the registration the host holds. A
    /// removal that is answered ends every registration of its binding that was written before it,
    /// those not yet answered too, and no registration written after it.
    fn settled(&self, reply_to: u64, body: &ResponseBody4) {
        self.settle(reply_to, Verdict::of_four(body));
    }

    /// Settles what the host's answer to request `reply_to` decides, for a connection of the third
    /// protocol, whose `Registered` answer names no registration and is the one of its request.
    fn settled_three(&self, reply_to: u64, body: &ResponseBody) {
        self.settle(reply_to, Verdict::of_three(body));
    }

    fn settle(&self, reply_to: u64, verdict: Verdict) {
        let Ok(mut held) = self.0.lock() else {
            return;
        };
        if let Some(binding_id) = held.restoring.remove(&reply_to) {
            // A restore the host took in carries the record it set or left. Nothing else does.
            if verdict == Verdict::RestoreTaken {
                let taken = held.restores.entry(binding_id).or_insert(0);
                *taken = taken.saturating_add(1);
            }
        } else if let Some(attempt) = held.trying.remove(&reply_to) {
            if !attempt.ended
                && matches!(
                    verdict,
                    Verdict::Registered { echoed }
                        if echoed.is_none_or(|echoed| echoed == attempt.registration)
                )
                && held
                    .live
                    .get(&attempt.binding_id)
                    .is_none_or(|live| *live < attempt.registration)
            {
                held.live.insert(attempt.binding_id, attempt.registration);
            }
        } else if let Some(removal) = held.removing.remove(&reply_to)
            && verdict == Verdict::Removed
        {
            let Removal {
                binding_id,
                through,
            } = removal;
            if held
                .live
                .get(&binding_id)
                .is_some_and(|live| *live <= through)
            {
                held.live.remove(&binding_id);
            }
            held.trying.retain(|_, attempt| {
                attempt.binding_id != binding_id || attempt.registration > through
            });
        }
    }

    /// The registration the binding runs under, where the host answered one as registered.
    fn of(&self, binding_id: Uuid) -> Option<u64> {
        self.0
            .lock()
            .ok()
            .and_then(|held| held.live.get(&binding_id).copied())
    }

    /// Whether a request made under registration `number` may be written for the binding: the
    /// registration is the one the host answered as the binding's, and no removal of the binding
    /// has been written that covers it, whether or not the answer to that removal has been read.
    ///
    /// A removal written ends every registration written before it, so a request under one of them
    /// is refused from the moment the removal is written. A refusal is final: the number is never
    /// the binding's again, since each registration is given a number nothing else has had.
    pub(crate) fn admit(&self, binding_id: Uuid, number: RegistrationNo) -> bool {
        let Ok(held) = self.0.lock() else {
            return false;
        };
        held.live.get(&binding_id) == Some(&number.get())
            && !held
                .removing
                .values()
                .any(|removal| removal.binding_id == binding_id && removal.through >= number.get())
    }

    /// The number of the registration the binding runs under, where the host answered one as
    /// registered.
    #[cfg(feature = "testing")]
    pub(crate) fn live(&self, binding_id: Uuid) -> Option<RegistrationNo> {
        self.of(binding_id).map(RegistrationNo)
    }

    /// Whether what carries `registration` belongs to the binding's registration, or to one the host
    /// has not yet answered, whose first notices can be read before its answer.
    fn is_current(&self, binding_id: Uuid, registration: u64) -> bool {
        self.0.lock().is_ok_and(|held| {
            held.live.get(&binding_id) == Some(&registration)
                || held.trying.values().any(|attempt| {
                    attempt.binding_id == binding_id && attempt.registration == registration
                })
        })
    }
}

/// Turns a request into the frame of `/4`.
///
/// A registration is given its number here, as the request is written, so that what the host
/// writes about it can never arrive before the client knows the number, and the number is
/// returned. `minting` is false when only the size of the frame is wanted, which records nothing.
pub(crate) fn request_of(
    request: Request,
    registrations: &Registrations,
    minting: bool,
    through: Option<Through>,
) -> (Request4, Option<RegistrationNo>) {
    let Request { request_id, body } = request;
    let mut minted = None;
    let body = match body {
        RequestBody::Hello { protocol } => RequestBody4::Hello { protocol },
        RequestBody::Verify { nonce } => RequestBody4::Verify { nonce },
        RequestBody::RegisterBinding(binding) => {
            let registration = if minting {
                let number = registrations.begin(request_id, binding.binding_id);
                minted = Some(number);
                number.get()
            } else {
                u64::MAX
            };
            RequestBody4::RegisterBinding(Box::new(BindingRegistration4 {
                registration,
                binding: *binding,
            }))
        }
        RequestBody::Event { binding_id, event } => RequestBody4::Event { binding_id, event },
        RequestBody::Snapshot {
            binding_id,
            deadline_ms,
        } => RequestBody4::Snapshot {
            binding_id,
            deadline_ms,
        },
        RequestBody::PrepareAction(call) => RequestBody4::PrepareAction(call),
        RequestBody::Checkpoint {
            binding_id,
            deadline_ms,
        } => RequestBody4::Checkpoint {
            binding_id,
            deadline_ms,
        },
        // A restore carries the position of the state where the caller holds one: the host sets its
        // record of what the instance consumed from it, and a restore without one leaves the record
        // where it was and no longer clean.
        RequestBody::Restore {
            binding_id,
            state,
            deadline_ms,
        } => {
            if minting {
                registrations.restore(request_id, binding_id);
            }
            RequestBody4::Restore {
                binding_id,
                registration: registrations.of(binding_id).unwrap_or(0),
                state,
                through,
                deadline_ms,
            }
        }
        RequestBody::Unbind { binding_id } => {
            if minting {
                registrations.removal(request_id, binding_id);
            }
            RequestBody4::Unbind { binding_id }
        }
        RequestBody::Health => RequestBody4::Health,
        RequestBody::Decode(call) => RequestBody4::Decode(call),
        RequestBody::Encode(call) => RequestBody4::Encode(call),
        RequestBody::ReviseFacts { binding_id, facts } => {
            RequestBody4::ReviseFacts { binding_id, facts }
        }
        RequestBody::ReviseAttachments {
            binding_id,
            attachments,
        } => RequestBody4::ReviseAttachments {
            binding_id,
            attachments,
        },
        RequestBody::Privacy { private } => RequestBody4::Privacy { private },
    };
    (Request4 { request_id, body }, minted)
}

/// Notes in the book what a request of the third protocol decides about registrations, as it is
/// written: the number a registration is given, and the removal that ends the registrations
/// written before it. Returns the number where the request is a registration.
pub(crate) fn noted(request: &Request, registrations: &Registrations) -> Option<RegistrationNo> {
    match &request.body {
        RequestBody::RegisterBinding(binding) => {
            Some(registrations.begin(request.request_id, binding.binding_id))
        }
        RequestBody::Unbind { binding_id } => {
            registrations.removal(request.request_id, *binding_id);
            None
        }
        _ => None,
    }
}

/// What the fourth protocol adds to an answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Added {
    /// What a checkpoint says the instance has consumed, where the host's writer is open.
    pub(crate) consumed: Option<Consumed>,
    /// For the answer to a restore: whether the host set its record of what the instance consumed.
    pub(crate) record: Option<RecordState>,
    /// For the answer to an event: the bytes the host's queue can still take after it.
    pub(crate) free_bytes: Option<u64>,
}

/// What one frame read from the host comes to, in the words of `/3` and what the fourth protocol
/// adds to them.
#[derive(Debug)]
pub(crate) enum Read {
    /// The answer to a request.
    Answer {
        /// The request it answers.
        reply_to: u64,
        /// The answer, in the words of `/3`.
        body: ResponseBody,
        /// What the fourth protocol adds to it.
        added: Added,
    },
    /// A notice, in the words of `/3`, and what the fourth protocol adds to it.
    Notice {
        /// The notice.
        notice: Notice,
        /// What is added to it.
        beyond: Beyond,
    },
    /// What an instance has consumed.
    Consumed(ConsumedReport),
}

impl Read {
    /// A frame of `/3`, which adds nothing. An answer is settled in the book before it is
    /// returned, as on `/4`.
    pub(crate) fn of_three(frame: Frame, registrations: &Registrations) -> Self {
        match frame {
            Frame::Response { reply_to, body } => {
                registrations.settled_three(reply_to, &body);
                Self::Answer {
                    reply_to,
                    body,
                    added: Added::default(),
                }
            }
            Frame::Notice(notice) => Self::Notice {
                notice,
                beyond: Beyond::default(),
            },
        }
    }
}

/// Turns a frame of `/4` into what it comes to, or into nothing when it is a notice of a
/// registration the client gave up.
pub(crate) fn frame_of(frame: Frame4, registrations: &Registrations) -> Option<Read> {
    match frame {
        Frame4::Response { reply_to, body } => {
            let added = added_of(&body);
            registrations.settled(reply_to, &body);
            Some(Read::Answer {
                reply_to,
                body: response_of(body),
                added,
            })
        }
        Frame4::Notice(notice) => read_of(notice, registrations),
    }
}

/// What an answer adds to its `/3` form.
fn added_of(body: &ResponseBody4) -> Added {
    match body {
        ResponseBody4::Called { value, record, .. } => Added {
            consumed: match value {
                Some(CallValue4::Checkpointed(checkpointed)) => checkpointed.consumed.clone(),
                _ => None,
            },
            record: *record,
            ..Added::default()
        },
        ResponseBody4::Admitted { free_bytes, .. } => Added {
            free_bytes: Some(*free_bytes),
            ..Added::default()
        },
        _ => Added::default(),
    }
}

/// What a notice comes to, for a reader of the fourth protocol: the notice of `/3` and what the
/// fourth adds to it, or what an instance has consumed, stamped with how many restores of its
/// binding the host had answered when the report was read.
fn read_of(notice: Notice4, registrations: &Registrations) -> Option<Read> {
    if let Notice4::Consumed {
        binding_id,
        registration,
        generation,
        clean,
        native,
        terminal,
    } = &notice
    {
        return registrations
            .is_current(*binding_id, *registration)
            .then(|| {
                Read::Consumed(ConsumedReport {
                    binding_id: *binding_id,
                    generation: *generation,
                    clean: *clean,
                    native: native.clone(),
                    terminal: terminal.clone(),
                    restores: registrations.restores_of(*binding_id),
                })
            });
    }
    let beyond = match &notice {
        Notice4::Fault {
            event, generation, ..
        } => Beyond {
            event: event.clone(),
            generation: *generation,
            ..Beyond::default()
        },
        _ => Beyond::default(),
    };
    notice_of(notice, registrations).map(|notice| Read::Notice { notice, beyond })
}

fn response_of(body: ResponseBody4) -> ResponseBody {
    match body {
        ResponseBody4::Hello {
            protocol,
            descriptor,
        } => ResponseBody::Hello {
            protocol,
            descriptor: Box::new(descriptor.proven_members()),
        },
        ResponseBody4::Verified(proof) => ResponseBody::Verified(proof),
        ResponseBody4::Registered {
            origin, elapsed_ms, ..
        } => ResponseBody::Registered { origin, elapsed_ms },
        ResponseBody4::Admitted {
            admission,
            lost_events,
            lost_bytes,
            ..
        } => ResponseBody::Admitted {
            admission,
            lost_events,
            lost_bytes,
        },
        ResponseBody4::Called {
            value,
            fault,
            document,
            ..
        } => ResponseBody::Called {
            value: value.map(|value| match value {
                CallValue4::Document => CallValue::Document,
                CallValue4::Plan(plan) => CallValue::Plan(plan),
                CallValue4::Checkpointed(checkpointed) => CallValue::State(checkpointed.state),
                CallValue4::Decoded(decoded) => CallValue::Decoded(decoded),
                CallValue4::Encoded(encoded) => CallValue::Encoded(encoded),
            }),
            fault,
            document,
        },
        ResponseBody4::Unbound { existed } => ResponseBody::Unbound { existed },
        ResponseBody4::Revised => ResponseBody::Revised,
        ResponseBody4::PrivacySet { private } => ResponseBody::PrivacySet { private },
        ResponseBody4::Health(health) => ResponseBody::Health(health),
        ResponseBody4::Refused {
            request,
            detail,
            disabled,
        } => ResponseBody::Refused {
            request,
            detail,
            disabled,
        },
    }
}

fn notice_of(notice: Notice4, registrations: &Registrations) -> Option<Notice> {
    if !registrations.is_current(notice.binding_id(), notice.registration()) {
        return None;
    }
    match notice {
        Notice4::Document {
            binding_id,
            call,
            document,
            last,
            nodes,
            ..
        } => Some(Notice::Document {
            binding_id,
            call,
            document,
            last,
            nodes,
        }),
        Notice4::Gap {
            binding_id,
            events,
            bytes,
            documents,
            ..
        } => Some(Notice::Gap {
            binding_id,
            events,
            bytes,
            documents,
        }),
        Notice4::Fault {
            binding_id,
            call,
            detail,
            faults_in_window,
            ..
        } => Some(Notice::Fault {
            binding_id,
            call,
            detail,
            faults_in_window,
        }),
        Notice4::Disabled {
            binding_id, reason, ..
        } => Some(Notice::Disabled { binding_id, reason }),
        // What the instance consumed is not a notice of `/3`: `read_of` hands it on beside them.
        Notice4::Consumed { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding() -> Uuid {
        Uuid::from_bytes([7; 16])
    }

    fn document(registration: u64) -> Notice4 {
        Notice4::Document {
            binding_id: binding(),
            registration,
            call: "observe".to_owned(),
            document: 1,
            last: true,
            nodes: Vec::new(),
        }
    }

    fn registered(registration: u64) -> ResponseBody4 {
        ResponseBody4::Registered {
            registration,
            origin: "cached".to_owned(),
            elapsed_ms: 1,
        }
    }

    fn refused() -> ResponseBody4 {
        ResponseBody4::Refused {
            request: "register_binding".to_owned(),
            detail: "refused".to_owned(),
            disabled: false,
        }
    }

    /// Writes a registration of the binding as request `request_id` and returns its number.
    fn register(registrations: &Registrations, request_id: u64) -> u64 {
        registrations.begin(request_id, binding()).get()
    }

    #[test]
    fn a_registration_never_repeats_an_earlier_one_of_the_binding() {
        let registrations = Registrations::default();
        let first = register(&registrations, 1);
        let second = register(&registrations, 2);
        assert_ne!(first, second, "a registration repeated the one before it");
        // A second connection's registrations are not the first's either.
        let other = Registrations::default();
        let third = register(&other, 1);
        assert!(
            third != first && third != second,
            "a registration repeated one of an earlier connection"
        );
    }

    #[test]
    fn a_registration_is_the_bindings_when_the_host_answers_it_as_registered() {
        let registrations = Registrations::default();
        let first = register(&registrations, 1);
        assert_eq!(
            registrations.of(binding()),
            None,
            "a registration was the binding's before the host answered it"
        );
        registrations.settled(1, &registered(first));
        assert_eq!(registrations.of(binding()), Some(first));
    }

    #[test]
    fn a_refused_duplicate_keeps_the_registration_the_host_holds() {
        let registrations = Registrations::default();
        let first = register(&registrations, 1);
        registrations.settled(1, &registered(first));
        let second = register(&registrations, 2);
        // While its answer is awaited, the notices of both are the binding's.
        assert!(notice_of(document(first), &registrations).is_some());
        assert!(notice_of(document(second), &registrations).is_some());
        registrations.settled(2, &refused());
        assert_eq!(
            registrations.of(binding()),
            Some(first),
            "a refused duplicate took the binding's registration"
        );
        assert!(
            matches!(
                notice_of(document(first), &registrations),
                Some(Notice::Document { document: 1, .. })
            ),
            "a notice of the registration the host holds was dropped"
        );
        assert!(
            notice_of(document(second), &registrations).is_none(),
            "a notice of the refused registration was kept"
        );
    }

    #[test]
    fn a_registration_the_host_refused_leaves_nothing_behind() {
        let registrations = Registrations::default();
        register(&registrations, 1);
        registrations.settled(1, &refused());
        let held = registrations.0.lock().expect("the record is usable");
        assert!(
            held.trying.is_empty() && held.live.is_empty() && held.removing.is_empty(),
            "a refused registration left a record: {held:?}"
        );
    }

    #[test]
    fn a_removal_the_host_answered_leaves_nothing_behind() {
        let registrations = Registrations::default();
        let first = register(&registrations, 1);
        registrations.settled(1, &registered(first));
        registrations.removal(2, binding());
        registrations.settled(2, &ResponseBody4::Unbound { existed: true });
        assert_eq!(registrations.of(binding()), None);
        assert!(
            notice_of(document(first), &registrations).is_none(),
            "a notice of a removed registration was kept"
        );
        let held = registrations.0.lock().expect("the record is usable");
        assert!(
            held.trying.is_empty() && held.live.is_empty() && held.removing.is_empty(),
            "a removal left a record: {held:?}"
        );
    }

    #[test]
    fn a_removal_answered_after_a_later_registration_keeps_the_later_one() {
        let registrations = Registrations::default();
        let first = register(&registrations, 1);
        registrations.settled(1, &registered(first));
        registrations.removal(2, binding());
        // The host removes the first, registers the second, and the second's answer is read before
        // the removal's.
        let second = register(&registrations, 3);
        registrations.settled(3, &registered(second));
        registrations.settled(2, &ResponseBody4::Unbound { existed: true });
        assert_eq!(
            registrations.of(binding()),
            Some(second),
            "a removal of the first registration ended the second"
        );
    }

    #[test]
    fn a_registration_answered_after_a_later_one_took_its_place_does_not_replace_it() {
        let registrations = Registrations::default();
        let first = register(&registrations, 1);
        // The caller stops waiting for the answer and unbinds. The host removes the first
        // registration and answers the unbind before the first registration's answer is read.
        registrations.removal(2, binding());
        registrations.settled(2, &ResponseBody4::Unbound { existed: true });
        assert!(
            notice_of(document(first), &registrations).is_none(),
            "a notice of a registration the unbind removed was kept while its answer was unread"
        );
        // A second registration is made and answered.
        let second = register(&registrations, 3);
        registrations.settled(3, &registered(second));
        // The first registration's answer is read last.
        registrations.settled(1, &registered(first));
        assert_eq!(
            registrations.of(binding()),
            Some(second),
            "a late answer of the first registration replaced the second"
        );
        assert!(
            matches!(
                notice_of(document(second), &registrations),
                Some(Notice::Document { document: 1, .. })
            ),
            "a notice of the registration the host holds was dropped"
        );
        assert!(
            notice_of(document(first), &registrations).is_none(),
            "a notice of the removed registration was kept"
        );
        let request = Request {
            request_id: 9,
            body: RequestBody::Restore {
                binding_id: binding(),
                state: vec![1],
                deadline_ms: 50,
            },
        };
        let RequestBody4::Restore { registration, .. } =
            request_of(request, &registrations, true, None).0.body
        else {
            panic!("a restore is a restore");
        };
        assert_eq!(
            registration, second,
            "a restore named a registration the host had removed"
        );
        let held = registrations.0.lock().expect("the record is usable");
        assert!(
            held.trying.is_empty() && held.removing.is_empty(),
            "the answers left a record behind: {held:?}"
        );
    }

    #[test]
    fn a_registration_answered_after_the_unbind_that_ended_it_was_written_is_not_kept() {
        let registrations = Registrations::default();
        let first = register(&registrations, 1);
        // The unbind is written before the host's answer to the registration is read.
        registrations.removal(2, binding());
        registrations.settled(1, &registered(first));
        assert_eq!(
            registrations.of(binding()),
            None,
            "a registration that an unbind already ended became the binding's"
        );
        registrations.settled(2, &ResponseBody4::Unbound { existed: true });
        assert_eq!(registrations.of(binding()), None);
        assert!(
            notice_of(document(first), &registrations).is_none(),
            "a notice of a removed registration was kept"
        );
        let held = registrations.0.lock().expect("the record is usable");
        assert!(
            held.trying.is_empty() && held.live.is_empty() && held.removing.is_empty(),
            "the answers left a record behind: {held:?}"
        );
    }

    #[test]
    fn a_registration_answered_after_a_later_one_was_installed_does_not_replace_it() {
        let registrations = Registrations::default();
        let first = register(&registrations, 1);
        let second = register(&registrations, 2);
        // The answers are read in the reverse of the order the requests were written.
        registrations.settled(2, &registered(second));
        registrations.settled(1, &registered(first));
        assert_eq!(
            registrations.of(binding()),
            Some(second),
            "an answer of an earlier registration replaced a later one"
        );
    }

    #[test]
    fn a_removal_written_after_a_second_registration_ends_the_binding_whichever_answer_is_read_first()
     {
        for removal_first in [false, true] {
            let registrations = Registrations::default();
            let first = register(&registrations, 1);
            registrations.settled(1, &registered(first));
            // A second registration of the binding is written while the first stands, and the
            // unbind after it. The host refuses the second as a duplicate and removes the first.
            let second = register(&registrations, 2);
            registrations.removal(3, binding());
            let unbound = ResponseBody4::Unbound { existed: true };
            if removal_first {
                registrations.settled(3, &unbound);
                registrations.settled(2, &refused());
            } else {
                registrations.settled(2, &refused());
                registrations.settled(3, &unbound);
            }
            assert_eq!(
                registrations.of(binding()),
                None,
                "a registration was the binding's after the unbind that removed it was answered"
            );
            assert!(
                notice_of(document(first), &registrations).is_none(),
                "a notice of the removed registration was kept"
            );
            assert!(
                notice_of(document(second), &registrations).is_none(),
                "a notice of the refused registration was kept"
            );
            let held = registrations.0.lock().expect("the record is usable");
            assert!(
                held.trying.is_empty() && held.live.is_empty() && held.removing.is_empty(),
                "the answers left a record behind: {held:?}"
            );
        }
    }

    #[test]
    fn a_registration_written_after_a_removal_is_kept_when_the_removals_answer_is_read_first() {
        let registrations = Registrations::default();
        // The unbind is written, then a registration of the binding. The unbind's answer is read
        // before the registration's.
        registrations.removal(1, binding());
        let later = register(&registrations, 2);
        registrations.settled(1, &ResponseBody4::Unbound { existed: false });
        assert!(
            notice_of(document(later), &registrations).is_some(),
            "a notice of a registration written after the unbind was dropped"
        );
        registrations.settled(2, &registered(later));
        assert_eq!(
            registrations.of(binding()),
            Some(later),
            "a removal ended a registration written after it"
        );
    }

    fn handle(number: u32) -> kr_protocol::ids::SourceEventHandle {
        kr_protocol::ids::SourceEventHandle::new(format!("src-{number}")).expect("a handle")
    }

    fn live(registrations: &Registrations) -> u64 {
        let current = register(registrations, 1);
        registrations.settled(1, &registered(current));
        current
    }

    fn consumed_notice(registration: u64) -> Notice4 {
        Notice4::Consumed {
            binding_id: binding(),
            registration,
            generation: 1,
            clean: true,
            native: Some(handle(3)),
            terminal: Some(handle(4)),
        }
    }

    fn restore_request(request_id: u64) -> Request {
        Request {
            request_id,
            body: RequestBody::Restore {
                binding_id: binding(),
                state: vec![1, 2, 3],
                deadline_ms: 50,
            },
        }
    }

    #[test]
    fn kr_req_24_24_a_checkpoints_answer_carries_what_the_instance_consumed_and_a_restores_its_record()
     {
        let registrations = Registrations::default();
        let current = live(&registrations);
        let consumed = Consumed {
            registration: current,
            generation: 1,
            clean: true,
            native: Some(handle(5)),
            terminal: None,
        };
        let checkpointed = ResponseBody4::Called {
            value: Some(CallValue4::Checkpointed(Box::new(
                crate::protocol4::Checkpointed {
                    state: vec![9],
                    consumed: Some(consumed.clone()),
                },
            ))),
            fault: None,
            document: None,
            record: None,
        };
        let Some(Read::Answer { body, added, .. }) = frame_of(
            Frame4::Response {
                reply_to: 20,
                body: checkpointed,
            },
            &registrations,
        ) else {
            panic!("an answer is read as one");
        };
        assert_eq!(added.consumed, Some(consumed));
        assert!(matches!(
            body,
            ResponseBody::Called {
                value: Some(CallValue::State(state)),
                ..
            } if state == vec![9]
        ));

        let restored = ResponseBody4::Called {
            value: None,
            fault: None,
            document: None,
            record: Some(RecordState::Set),
        };
        let Some(Read::Answer { added, .. }) = frame_of(
            Frame4::Response {
                reply_to: 21,
                body: restored,
            },
            &registrations,
        ) else {
            panic!("an answer is read as one");
        };
        assert_eq!(added.record, Some(RecordState::Set));
        assert_eq!(added.consumed, None);
    }

    #[test]
    fn kr_req_24_24_an_admissions_answer_carries_the_room_left_in_the_hosts_queue() {
        let registrations = Registrations::default();
        let admitted = |free_bytes| ResponseBody4::Admitted {
            admission: "queued".to_owned(),
            lost_events: 0,
            lost_bytes: 0,
            free_bytes,
        };
        let Some(Read::Answer { body, added, .. }) = frame_of(
            Frame4::Response {
                reply_to: 30,
                body: admitted(4_000_000),
            },
            &registrations,
        ) else {
            panic!("an answer is read as one");
        };
        assert_eq!(added.free_bytes, Some(4_000_000));
        assert!(matches!(
            body,
            ResponseBody::Admitted { ref admission, .. } if admission == "queued"
        ));
        // A host with no queue left to report is read as full, not as unknown.
        let Some(Read::Answer { added, .. }) = frame_of(
            Frame4::Response {
                reply_to: 31,
                body: admitted(0),
            },
            &registrations,
        ) else {
            panic!("an answer is read as one");
        };
        assert_eq!(added.free_bytes, Some(0));
        // The third protocol says nothing about room.
        let Read::Answer { added, .. } = Read::of_three(
            Frame::Response {
                reply_to: 32,
                body: ResponseBody::Admitted {
                    admission: "queued".to_owned(),
                    lost_events: 0,
                    lost_bytes: 0,
                },
            },
            &Registrations::default(),
        ) else {
            panic!("an answer is read as one");
        };
        assert_eq!(added.free_bytes, None);
    }

    #[test]
    fn kr_req_24_24_a_report_of_what_was_consumed_is_passed_on_with_the_restores_taken_in() {
        let registrations = Registrations::default();
        let current = live(&registrations);
        let report = |restores| ConsumedReport {
            binding_id: binding(),
            generation: 1,
            clean: true,
            native: Some(handle(3)),
            terminal: Some(handle(4)),
            restores,
        };
        assert!(matches!(
            frame_of(Frame4::Notice(consumed_notice(current)), &registrations),
            Some(Read::Consumed(read)) if read == report(0)
        ));

        // A restore the host answered with a record is taken in; one it refused is not.
        request_of(restore_request(30), &registrations, true, None);
        request_of(restore_request(31), &registrations, true, None);
        for (reply_to, body) in [
            (
                30,
                ResponseBody4::Called {
                    value: None,
                    fault: None,
                    document: None,
                    record: Some(RecordState::NotSet),
                },
            ),
            (31, refused()),
        ] {
            frame_of(Frame4::Response { reply_to, body }, &registrations);
        }
        assert!(matches!(
            frame_of(Frame4::Notice(consumed_notice(current)), &registrations),
            Some(Read::Consumed(read)) if read == report(1)
        ));

        // A report of a registration the binding no longer runs under is nobody's.
        assert!(
            frame_of(
                Frame4::Notice(consumed_notice(current + 100)),
                &registrations
            )
            .is_none()
        );
    }

    #[test]
    fn kr_req_24_24_a_fault_carries_the_event_that_trapped_and_the_generation_after_it() {
        let registrations = Registrations::default();
        let current = live(&registrations);
        let fault = Notice4::Fault {
            binding_id: binding(),
            registration: current,
            call: "observe".to_owned(),
            detail: "trapped".to_owned(),
            faults_in_window: 1,
            event: Some(handle(8)),
            generation: 3,
        };
        let Some(Read::Notice { notice, beyond }) = frame_of(Frame4::Notice(fault), &registrations)
        else {
            panic!("a fault is read as a notice");
        };
        assert!(matches!(notice, Notice::Fault { .. }));
        assert_eq!(beyond.event, Some(handle(8)));
        assert_eq!(beyond.generation, 3);
    }

    #[test]
    fn a_restore_carries_the_registration_of_its_binding_and_the_position_it_is_given() {
        let registrations = Registrations::default();
        let current = live(&registrations);
        let RequestBody4::Restore {
            registration,
            through,
            state,
            ..
        } = request_of(restore_request(9), &registrations, true, None)
            .0
            .body
        else {
            panic!("a restore is a restore");
        };
        assert_eq!(registration, current);
        assert_eq!(through, None);
        assert_eq!(state, vec![1, 2, 3]);

        let position = Through {
            native: Some(handle(1)),
            terminal: Some(handle(2)),
        };
        let RequestBody4::Restore { through, .. } = request_of(
            restore_request(10),
            &registrations,
            true,
            Some(position.clone()),
        )
        .0
        .body
        else {
            panic!("a restore is a restore");
        };
        assert_eq!(through, Some(position));
    }
}
