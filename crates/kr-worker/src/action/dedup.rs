//! De-duplication's two rules that are not about the payload digest.
//!
//! The digest rule lives in [`crate::journal`]: an exact duplicate returns the retained receipt,
//! and an identifier reused with a different payload is `ID_CONFLICT`. Two other rules keep the
//! same boundary honest, and both are here because both are decisions rather than lookups.
//!
//! * **A service cannot choose a new identifier to evade de-duplication.** Section 23: if an
//!   upstream result is uncertain, an explicit later user request needs a new action identifier and
//!   must *show* the earlier unknown result. So a fresh action for a subject that already carries
//!   an uncertain outcome is refused unless its preconditions name that action and the revision at
//!   which the caller saw it. A service that wanted to hide the uncertainty would have to name the
//!   receipt it was hiding. The caller has to have been shown that revision by `action.read`
//!   ([`ShownReceipts`]); quoting a revision it has not read does not show it.
//! * **Eight outstanding mutations per device and session.** A caller that keeps submitting
//!   without waiting is holding durable admissions this host has to revalidate and settle. The
//!   limit is section 9's, and the negotiated limit lowers it rather than raising it.

use std::collections::{HashMap, VecDeque};

use kr_protocol::envelope::{MutationRequest, ParamsValue};
use kr_protocol::ids::{ActionId, ActorId};
use kr_protocol::limits::MAX_OUTSTANDING_MUTATIONS;
use kr_protocol::method::Method;
use kr_protocol::wire::WireMessage;

use crate::error::{Result, WorkerError};

/// What a fresh action showed about the uncertain outcome it supersedes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Supersession {
    /// The earlier action this request supersedes.
    pub action_id: ActionId,
    /// The receipt revision at which the caller saw that action's result.
    pub revision: u64,
}

/// The uncertain outcome that stands in a fresh action's way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Uncertain {
    /// The action whose outcome is uncertain.
    pub action_id: ActionId,
    /// The revision its receipt currently stands at.
    pub revision: u64,
}

/// How many receipts' revisions the worker remembers having shown, in all.
const MAX_SHOWN_RECEIPTS: usize = 1024;

/// The revision of an action's receipt that each actor has been shown by `action.read`, since this
/// worker started.
///
/// A later request that supersedes an uncertain outcome has to quote the revision it was shown,
/// and this is what the worker checks the quote against: the revision is a number anyone can
/// write, and only a read of the receipt shows it. The record is kept in memory and bounded; a
/// worker that restarted, or that let an entry go for room, has not shown it, and the caller reads
/// the receipt again. Nothing here is a grant of anything: it says what was shown, and the request
/// that quotes it is still admitted or refused on its own authority.
///
/// The bound is shared, and what goes for room is the oldest entry of the actor that holds the
/// most: an actor that reads a great many receipts gives up its own oldest entries first, and
/// pushes out another actor's only while that actor holds more than it does. Reading a receipt
/// again makes its entry as new as that read.
#[derive(Debug, Default)]
pub struct ShownReceipts {
    shown: HashMap<(ActorId, ActionId), u64>,
    /// The entries, oldest first.
    oldest: VecDeque<(ActorId, ActionId)>,
    /// How many entries each actor holds.
    held: HashMap<ActorId, usize>,
}

impl ShownReceipts {
    /// Notes that `actor` was shown `action`'s receipt at `revision`, in place of any revision it
    /// was shown before.
    pub fn show(&mut self, actor: &ActorId, action: ActionId, revision: u64) {
        let key = (actor.clone(), action);
        if self.shown.insert(key.clone(), revision).is_some() {
            if let Some(at) = self.oldest.iter().position(|held| *held == key) {
                self.oldest.remove(at);
            }
        } else {
            *self.held.entry(actor.clone()).or_default() += 1;
        }
        self.oldest.push_back(key);
        while self.oldest.len() > MAX_SHOWN_RECEIPTS {
            self.make_room();
        }
    }

    /// Lets go of the oldest entry of the actor that holds the most, the one whose entry is oldest
    /// where several hold as many.
    fn make_room(&mut self) {
        let most = self.held.values().copied().max().unwrap_or(0);
        let Some(at) = self
            .oldest
            .iter()
            .position(|(actor, _)| self.held.get(actor).copied() == Some(most))
        else {
            return;
        };
        let Some(key) = self.oldest.remove(at) else {
            return;
        };
        self.shown.remove(&key);
        if let Some(count) = self.held.get_mut(&key.0) {
            *count -= 1;
            if *count == 0 {
                self.held.remove(&key.0);
            }
        }
    }

    /// Returns the revision of `action`'s receipt that `actor` was last shown, when it was.
    #[must_use]
    pub fn revision(&self, actor: &ActorId, action: ActionId) -> Option<u64> {
        self.shown.get(&(actor.clone(), action)).copied()
    }
}

/// Tells whether an uncertain receipt holds back a request that is `identity` among the requests of
/// its method.
///
/// The subject of some methods is the target alone, so every request of such a method in a session
/// has the digest of every other: the answers to two questions, the cancellations of two questions,
/// and the questions or alerts of one source. What tells them apart is in the envelope the receipt
/// kept, and a request for something else is not a new identifier for the same ask. So only an
/// uncertain request with the same identity stands in the way: the question an answer or a
/// cancellation names, the request identifier a question is asked under, the de-duplication
/// identifier an alert is raised under. `identity_of` reads it from the parameters `P` of the method.
///
/// `intent` is that envelope, when the receipt still has one. A receipt that has none (privacy mode
/// withholds it once an action settles), whose envelope does not decode, that is not a request for
/// `method`, or whose parameters are not `P` names no identity, and holds the request back: this
/// rule refuses where it cannot tell.
#[must_use]
pub fn holds_back<P: WireMessage, I: PartialEq>(
    method: Method,
    intent: Option<&[u8]>,
    identity: &I,
    identity_of: impl Fn(&P) -> I,
) -> bool {
    let Some(params) = retained_params(method, intent) else {
        return true;
    };
    match params.to_typed::<P>() {
        Ok(params) => identity_of(&params) == *identity,
        Err(_) => true,
    }
}

fn retained_params(method: Method, intent: Option<&[u8]>) -> Option<ParamsValue> {
    let earlier =
        kr_cbor::from_canonical_slice::<MutationRequest>(intent?, &kr_cbor::Limits::DEFAULT)
            .ok()?;
    (earlier.method.method() == Some(method)).then_some(earlier.params)
}

/// An uncertain item blocks the same request or any request if its identity is unreadable.
pub(crate) fn item_holds_back(intent: Option<&[u8]>, request_id: &str) -> bool {
    let Some(params) = retained_params(Method::ItemCreate, intent) else {
        return true;
    };
    retained_item_id(&params).is_none_or(|prior| prior == request_id)
}

/// A redacted file has an empty path, which the wire decoder must reject. Recognise only
/// the exact journal shape in that case. A request identifier alone is insufficient.
fn retained_item_id(params: &ParamsValue) -> Option<&str> {
    use kr_cbor::CanonicalValue;
    use kr_protocol::ids::SessionId;
    use kr_protocol::question::ItemCreateParams;
    use kr_protocol::scalars::Nullable;

    let CanonicalValue::Map(fields) = params.as_value() else {
        return None;
    };
    let id = fields.get("request_id")?.as_text()?;
    if id.trim().is_empty() || id.len() > 256 {
        return None;
    }
    if params.to_typed::<ItemCreateParams>().is_ok() {
        return Some(id);
    }
    let CanonicalValue::Map(item) = fields.get("item")? else {
        return None;
    };
    if fields.len() != 4
        || item.len() != 2
        || item.get("form")?.as_text()? != "file"
        || !item.get("path")?.as_text()?.is_empty()
    {
        return None;
    }
    kr_cbor::from_canonical_value::<SessionId>(fields.get("session_id")?).ok()?;
    kr_cbor::from_canonical_value::<Nullable<String>>(fields.get("agent_name")?).ok()?;
    Some(id)
}

/// Decides whether a fresh action may be admitted for a subject that already carries an uncertain
/// outcome.
///
/// `shown` is the revision of the named action's receipt that the caller was shown by
/// `action.read`, when it was shown one and its ingress is one that a person acts through.
///
/// # Errors
///
/// Returns [`WorkerError::PreconditionFailed`] when a fresh action would silently take the place
/// of an uncertain one, and when it names the wrong action, a revision the caller cannot have
/// seen, or one it was not shown.
pub fn check_supersession(
    uncertain: Option<Uncertain>,
    declared: Option<Supersession>,
    shown: Option<u64>,
) -> Result<()> {
    match (uncertain, declared) {
        // Nothing uncertain stands in the way. A request that names one anyway is naming a fact
        // that is not true of this subject, which is what a precondition failure is for.
        (None, None) => Ok(()),
        (None, Some(declared)) => Err(WorkerError::PreconditionFailed {
            detail: format!(
                "action {} is not an uncertain outcome of this subject",
                declared.action_id
            ),
        }),
        (Some(uncertain), None) => Err(WorkerError::PreconditionFailed {
            detail: format!(
                "action {} for this subject has an uncertain outcome; a later request has to name \
                 it and the revision it was read at, so the earlier result is shown rather than \
                 replaced by a new identifier",
                uncertain.action_id
            ),
        }),
        (Some(uncertain), Some(declared)) if declared.action_id != uncertain.action_id => {
            Err(WorkerError::PreconditionFailed {
                detail: format!(
                    "the uncertain outcome of this subject is action {}, not {}",
                    uncertain.action_id, declared.action_id
                ),
            })
        }
        (Some(uncertain), Some(declared)) if declared.revision != uncertain.revision => {
            // The caller is quoting a revision other than the one the receipt stands at. Either it
            // has not read the current result or it is quoting one that does not exist; both mean
            // the earlier result has not been shown.
            Err(WorkerError::PreconditionFailed {
                detail: format!(
                    "action {} stands at revision {}, and this request was read at {}",
                    uncertain.action_id, uncertain.revision, declared.revision
                ),
            })
        }
        (Some(_), Some(declared)) if shown != Some(declared.revision) => {
            Err(WorkerError::PreconditionFailed {
                detail: format!(
                    "this caller was not shown action {} at revision {} by action.read, so its \
                     result is not shown by naming it",
                    declared.action_id, declared.revision
                ),
            })
        }
        (Some(_), Some(_)) => Ok(()),
    }
}

/// Returns how many mutations one actor may hold admitted and unsettled at once.
///
/// Two bounds, and the smaller wins. Section 9's figure is what this build carries, and a peer
/// that offers a larger one is offering to send more than the host accepts. An offer of nought is
/// refused at the handshake rather than reached here, because a connection that admits nothing is
/// not a connection; the clamp below keeps this answer sound for any caller anyway.
///
/// This build has no configured host limit above section 9's default. When one arrives it replaces
/// the constant below rather than being compared against it.
#[must_use]
pub fn outstanding_limit(negotiated: u64) -> usize {
    let negotiated = usize::try_from(negotiated).unwrap_or(MAX_OUTSTANDING_MUTATIONS);
    negotiated.clamp(1, MAX_OUTSTANDING_MUTATIONS)
}

/// Returns whether a method's admission is bounded by the outstanding-mutation limit.
///
/// Two methods are not, and both for the same reason: each one *releases* what the limit counts.
/// `action.cancel` settles an undispatched intent, and `session.close` is the authorised stop
/// section 7 requires to proceed on the worker's current authority. An actor holding the limit
/// would otherwise be unable to reach either, and so unable to get below the limit again.
#[must_use]
pub const fn bounded_by_outstanding(method: kr_protocol::method::Method) -> bool {
    !matches!(
        method,
        kr_protocol::method::Method::ActionCancel | kr_protocol::method::Method::SessionClose
    )
}

/// Refuses a first admission that would exceed the outstanding-mutation limit.
///
/// # Errors
///
/// Returns [`WorkerError::QuotaExceeded`] when the actor already holds the limit.
pub fn check_outstanding(outstanding: usize, limit: usize) -> Result<()> {
    if outstanding >= limit {
        return Err(WorkerError::QuotaExceeded {
            detail: format!(
                "this actor already holds {outstanding} admitted mutations this host has not \
                 settled, and at most {limit} may be outstanding at once"
            ),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use kr_protocol::scalars::Uuid;

    fn action(byte: u8) -> ActionId {
        ActionId::new(Uuid::from_bytes([byte; 16]))
    }

    /// The envelope a worker keeps of a request for `method`.
    fn envelope(method: Method, params: ParamsValue) -> Vec<u8> {
        use kr_protocol::envelope::ActionTarget;
        use kr_protocol::ids::{ActionWindowId, EnvironmentId, RequestId};
        use kr_protocol::method::MethodVersion;
        use kr_protocol::scalars::{DurationMs, Nullable};
        kr_cbor::to_canonical_vec(&MutationRequest {
            request_id: RequestId::new(1),
            method: method.into(),
            method_version: MethodVersion::V1,
            action_id: action(1),
            grant_id: Nullable::null(),
            target: ActionTarget::environment(EnvironmentId::new(Uuid::from_bytes([9; 16]))),
            expected: ParamsValue::empty(),
            action_window_id: ActionWindowId::new("window-1").expect("a window identifier"),
            requested_ttl_ms: DurationMs::new(60_000),
            params,
        })
        .expect("encodes")
    }

    #[test]
    fn an_envelope_of_another_method_holds_a_request_back_whatever_its_parameters_read_as() {
        use kr_protocol::ids::{QuestionId, QuestionRevision, SessionId};
        use kr_protocol::question::QuestionCancelParams;
        let params = |question: u8| {
            ParamsValue::from_typed(&QuestionCancelParams {
                session_id: SessionId::new(Uuid::from_bytes([3; 16])),
                question_id: QuestionId::new(Uuid::from_bytes([question; 16])),
                expected_revision: QuestionRevision::new(1),
            })
            .expect("encodes")
        };
        let identity_of = |params: &QuestionCancelParams| params.question_id;
        let asked = QuestionId::new(Uuid::from_bytes([4; 16]));
        let cancelling = |question: u8| envelope(Method::QuestionCancel, params(question));

        // A cancellation of another question leaves this one alone; of this question, it holds
        // the request back.
        assert!(!holds_back(
            Method::QuestionCancel,
            Some(&cancelling(5)),
            &asked,
            identity_of
        ));
        assert!(holds_back(
            Method::QuestionCancel,
            Some(&cancelling(4)),
            &asked,
            identity_of
        ));
        // An envelope that is another method's names no cancellation, however its parameters read.
        let another = envelope(Method::QuestionAnswer, params(5));
        assert!(holds_back(
            Method::QuestionCancel,
            Some(&another),
            &asked,
            identity_of
        ));
    }

    #[test]
    fn a_retained_file_needs_a_readable_identity_and_complete_redacted_fields() {
        use kr_cbor::{CanonicalMap, CanonicalValue};
        use kr_protocol::ids::SessionId;
        use kr_protocol::question::{ItemCreateParams, ItemInput};
        use kr_protocol::scalars::Nullable;

        let file = ItemCreateParams {
            session_id: SessionId::new(Uuid::from_bytes([3; 16])),
            request_id: "prior".to_owned(),
            agent_name: Nullable::some("test agent".to_owned()),
            item: ItemInput::File {
                path: String::new(),
            },
        };
        let params = ParamsValue::from_typed(&file.redacted()).expect("encodes the stored form");
        assert_eq!(retained_item_id(&params), Some("prior"));
        assert!(params.to_typed::<ItemCreateParams>().is_err());
        let CanonicalValue::Map(fields) = params.into_value() else {
            panic!("item parameters are a map");
        };
        for (key, bad) in [
            ("request_id", CanonicalValue::Null),
            ("request_id", CanonicalValue::text("  ")),
            ("request_id", CanonicalValue::text("a".repeat(257))),
            ("agent_name", CanonicalValue::Bool(false)),
            ("session_id", CanonicalValue::Null),
            ("item", CanonicalValue::Null),
            ("unknown", CanonicalValue::Null),
        ] {
            let mut entries = fields.clone().into_entries();
            entries.retain(|(name, _)| name != key);
            entries.push((key.to_owned(), bad));
            let map = CanonicalMap::from_entries(entries).expect("unique keys");
            let intent = envelope(
                Method::ItemCreate,
                ParamsValue::new(CanonicalValue::Map(map)),
            );
            assert!(item_holds_back(Some(&intent), "other"), "{key}");
        }
    }

    #[test]
    fn a_subject_with_no_uncertain_outcome_admits_a_fresh_action() {
        assert!(check_supersession(None, None, None).is_ok());
    }

    #[test]
    fn a_new_identifier_cannot_quietly_take_an_uncertain_outcomes_place() {
        let uncertain = Uncertain {
            action_id: action(1),
            revision: 3,
        };
        let refused = check_supersession(Some(uncertain), None, None);
        assert!(matches!(
            refused,
            Err(WorkerError::PreconditionFailed { ref detail })
                if detail.contains(&action(1).to_string())
        ));
    }

    #[test]
    fn a_refusal_names_the_uncertain_outcome_before_the_action_it_was_quoted_for() {
        // A client reads the first identifier in these words as the action the host holds as the
        // uncertain outcome in the request's way.
        let uncertain = Uncertain {
            action_id: action(1),
            revision: 3,
        };
        let words = |refused: Result<()>| match refused {
            Err(WorkerError::PreconditionFailed { detail }) => detail,
            other => panic!("a precondition failure: {other:?}"),
        };
        let (newest, quoted) = (action(1).to_string(), action(2).to_string());

        let unquoted = words(check_supersession(Some(uncertain), None, None));
        assert!(unquoted.contains(&newest), "{unquoted}");
        let wrong = Supersession {
            action_id: action(2),
            revision: 3,
        };
        let another = words(check_supersession(Some(uncertain), Some(wrong), Some(3)));
        let at = |id: &String| another.find(id).expect("the action is named");
        assert!(at(&newest) < at(&quoted), "{another}");
    }

    #[test]
    fn an_explicit_later_request_that_shows_the_earlier_result_is_admitted() {
        let uncertain = Uncertain {
            action_id: action(1),
            revision: 3,
        };
        let shown = Supersession {
            action_id: action(1),
            revision: 3,
        };
        assert!(check_supersession(Some(uncertain), Some(shown), Some(3)).is_ok());
    }

    #[test]
    fn naming_another_action_does_not_show_this_subjects_result() {
        let uncertain = Uncertain {
            action_id: action(1),
            revision: 3,
        };
        let wrong = Supersession {
            action_id: action(2),
            revision: 3,
        };
        assert!(check_supersession(Some(uncertain), Some(wrong), Some(3)).is_err());
    }

    #[test]
    fn quoting_a_revision_the_caller_cannot_have_read_does_not_show_it() {
        let uncertain = Uncertain {
            action_id: action(1),
            revision: 3,
        };
        for revision in [0, 2, 4] {
            let stale = Supersession {
                action_id: action(1),
                revision,
            };
            assert!(
                check_supersession(Some(uncertain), Some(stale), Some(revision)).is_err(),
                "{revision}"
            );
        }
    }

    #[test]
    fn naming_an_uncertain_outcome_that_does_not_exist_is_refused() {
        let invented = Supersession {
            action_id: action(1),
            revision: 3,
        };
        assert!(check_supersession(None, Some(invented), Some(3)).is_err());
    }

    #[test]
    fn the_outstanding_limit_is_eight_and_the_smaller_bound_wins() {
        assert_eq!(MAX_OUTSTANDING_MUTATIONS, 8);
        assert_eq!(outstanding_limit(8), 8);
        assert_eq!(outstanding_limit(64), 8, "a larger offer does not raise it");
        assert_eq!(outstanding_limit(3), 3);
        assert_eq!(
            outstanding_limit(0),
            1,
            "the handshake refuses an offer of none; the clamp keeps this answer sound anyway"
        );
        assert_eq!(outstanding_limit(u64::MAX), 8);
    }

    #[test]
    fn the_two_methods_that_release_capacity_are_not_bounded_by_it() {
        use kr_protocol::method::Method;
        assert!(!bounded_by_outstanding(Method::ActionCancel));
        assert!(!bounded_by_outstanding(Method::SessionClose));
        for bounded in [
            Method::SessionAttach,
            Method::InputAcquire,
            Method::TerminalResize,
            Method::AgentApprovalRespond,
        ] {
            assert!(bounded_by_outstanding(bounded), "{bounded:?}");
        }
    }

    #[test]
    fn the_ninth_outstanding_mutation_is_refused() {
        for outstanding in 0..8 {
            assert!(check_outstanding(outstanding, 8).is_ok(), "{outstanding}");
        }
        let refused = check_outstanding(8, 8);
        assert!(matches!(refused, Err(WorkerError::QuotaExceeded { .. })));
        assert_eq!(
            refused.err().map(|error| error.code()),
            Some(kr_protocol::error::ErrorCode::QuotaExceeded)
        );
    }
}
