//! How the release of a host compares with this application's.
//!
//! A computer's side and this application can be of different releases. A host tells which in the
//! answer to `host.info`: the version of the protocol package it was built from. Two builds read
//! each other's frames while they are at one compatibility level
//! ([`kr_protocol::update::CompatibilityLevel`]), so a difference of release inside one level is no
//! difference.
//!
//! The version is taken from the answer by itself (`of_answer`), before the whole answer is read,
//! so an answer that this application cannot read still says which release wrote it. A difference
//! of levels alone says nothing: it is said of a failure only where data proves that it explains
//! the failure (an answer that cannot be read for its shape, and the refusal of a method that a
//! host of an earlier release does not have), and of no other.

use std::cmp::Ordering;

use kr_cbor::CanonicalValue;
use kr_protocol::envelope::ParamsValue;
use kr_protocol::hello::PackageVersion;
use kr_protocol::update::{CompatibilityLevel, THIS_LEVEL};
use serde::Serialize;

use crate::error::CommandError;

/// How the compatibility level of a host compares with this application's.
///
/// It describes one host and one attempt to reach it: whoever holds it holds it for that host and
/// that attempt, and a later attempt or another host starts from [`Self::Unknown`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Fit {
    /// The host is of an earlier compatibility level than this application.
    Older,
    /// The host is of a later compatibility level than this application.
    Newer,
    /// The host and this application are at one compatibility level.
    Same,
    /// The host did not say which release it is, so nothing is known.
    #[default]
    Unknown,
}

impl Fit {
    /// The fit of a host that said it was built from `host`, when it said so.
    #[must_use]
    pub fn of(host: Option<PackageVersion>) -> Self {
        let Some(version) = host else {
            return Self::Unknown;
        };
        match CompatibilityLevel::of(version).cmp(&THIS_LEVEL) {
            Ordering::Less => Self::Older,
            Ordering::Greater => Self::Newer,
            Ordering::Equal => Self::Same,
        }
    }

    /// Whether the fit tells nothing a person needs: the host is of this application's level, or
    /// did not say. What an interface reads leaves such a fit out.
    #[must_use]
    pub fn says_nothing(&self) -> bool {
        matches!(self, Self::Same | Self::Unknown)
    }

    /// Whether the host is known to be of another level than this application: the one state in
    /// which a failure can be explained by the difference.
    #[must_use]
    pub const fn differs(self) -> bool {
        matches!(self, Self::Older | Self::Newer)
    }
}

/// How the releases fit, as a failure to read an answer says it: the fit where the answer could not
/// be read for its shape ([`of_shape`]) and the host is known to be of another level, and unknown
/// in every other case, because then a difference of releases does not explain the failure.
#[must_use]
pub(crate) fn explaining(fit: Fit, error: &kr_cbor::CborError) -> Fit {
    if fit.differs() && of_shape(error) {
        fit
    } else {
        Fit::Unknown
    }
}

/// Whether an answer could not be read because of its shape: it holds a member, a variant, a text
/// that a closed enumeration does not have, or an extension that this application's types do not
/// know. The class is read from the decoder's own error: the schema check raises the first, second
/// and last before typed decoding runs, and the bridge gives the typed refusal of an unknown text its
/// own class, only in a read that follows the check and whose check found every place of the value
/// to have the kind that its shape gives. A failure of the bytes' own rules, and any other typed
/// failure (a value of the wrong kind, a number out of range, a missing member, a place that does
/// not have the kind its shape gives), are not of this class.
#[must_use]
pub(crate) fn of_shape(error: &kr_cbor::CborError) -> bool {
    matches!(error, kr_cbor::CborError::UnknownValue)
        || kr_protocol::wire::refusal_code(error)
            == kr_protocol::error::ErrorCode::UnsupportedSchema
}

/// The failure of a read of an answer that the host gave and this application could not read.
///
/// The host answered, so it is unread and not lost, and this build is why the answer is not read.
/// The words say so, and say what is true of the answer: that it holds something this application
/// does not know where its shape is the cause, and nothing more where it is not. They hold nothing
/// of the answer. The code is that of any failure to read a message. The fit rides on it only where
/// it explains the failure ([`explaining`]), and the advice to update rides with it and nowhere
/// else: with no fit, nothing says that a release is why the answer was not read, so the action
/// asks nothing of the person.
#[must_use]
pub(crate) fn unread(fit: Fit, error: kr_cbor::CborError) -> CommandError {
    use kr_client::retry::UserAction;

    let words = if of_shape(&error) {
        "the host's answer holds something that this application does not know"
    } else {
        "the host's answer could not be read"
    };
    let fit = explaining(fit, &error);
    let mut failure = CommandError::from(kr_client::ClientError::from(error));
    failure.message = words.to_owned();
    failure.user_action = if fit.differs() {
        UserAction::Update
    } else {
        UserAction::Nothing
    }
    .as_str()
    .into();
    failure.with_version_fit(fit)
}

/// How the release of the host that gave `answer` to `host.info` compares with this application's,
/// read from the one member of the answer that says it, and from nothing else of it.
///
/// A host of a later release can add to its answer a member that this application cannot read,
/// change one that it can, or carry a member of an extension that was not negotiated, and the whole
/// answer then fails its check. The member is taken out of the raw answer by itself and read into
/// its own type, so it still gives the version. A host that says nothing, a member that is no
/// version this application reads, and an answer that is no object are unknown: the whole answer is
/// read next, and it fails as it would have without this read.
#[must_use]
pub(crate) fn of_answer(answer: &ParamsValue) -> Fit {
    let CanonicalValue::Map(members) = answer.as_value() else {
        return Fit::Unknown;
    };
    members
        .get("package_version")
        .and_then(|member| kr_protocol::wire::from_value::<PackageVersion>(member).ok())
        .map_or(Fit::Unknown, |version| Fit::of(Some(version)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kr_protocol::hello::PACKAGE_VERSION;
    use kr_protocol::hostinfo::HostInfoResult;

    /// A release at the level above this build's.
    fn of_a_later_level() -> PackageVersion {
        if PACKAGE_VERSION.major == 0 {
            PackageVersion {
                minor: PACKAGE_VERSION.minor + 1,
                ..PACKAGE_VERSION
            }
        } else {
            PackageVersion {
                major: PACKAGE_VERSION.major + 1,
                minor: 0,
                patch: 0,
            }
        }
    }

    /// A release at the level below this build's.
    fn of_an_earlier_level() -> PackageVersion {
        if PACKAGE_VERSION.major == 0 {
            PackageVersion {
                minor: PACKAGE_VERSION
                    .minor
                    .checked_sub(1)
                    .expect("a level below this build's"),
                ..PACKAGE_VERSION
            }
        } else {
            PackageVersion {
                major: PACKAGE_VERSION.major - 1,
                minor: 0,
                patch: 0,
            }
        }
    }

    /// The fit follows the compatibility level and nothing else: a release of this level is the
    /// same whatever its patch number, and a host that says nothing is unknown.
    #[test]
    fn the_fit_follows_the_compatibility_level_alone() {
        assert_eq!(Fit::of(Some(of_an_earlier_level())), Fit::Older);
        assert_eq!(Fit::of(Some(of_a_later_level())), Fit::Newer);
        assert_eq!(Fit::of(Some(PACKAGE_VERSION)), Fit::Same);
        assert_eq!(
            Fit::of(Some(PackageVersion {
                patch: PACKAGE_VERSION.patch.saturating_add(1),
                ..PACKAGE_VERSION
            })),
            Fit::Same,
            "a later patch is the same level"
        );
        assert_eq!(Fit::of(None), Fit::Unknown);
        assert_eq!(Fit::default(), Fit::Unknown);
    }

    /// Only a fit that differs says something to a person.
    #[test]
    fn only_an_older_or_a_newer_host_says_something() {
        assert!(Fit::Same.says_nothing());
        assert!(Fit::Unknown.says_nothing());
        assert!(!Fit::Older.says_nothing());
        assert!(!Fit::Newer.says_nothing());
    }

    /// The narrow decode gives the version of an answer whose other members this build cannot
    /// read, which the whole answer's decode refuses.
    #[test]
    fn the_version_is_read_from_an_answer_whose_other_members_cannot_be_read() {
        let later = of_a_later_level();
        let answer = kr_cbor::to_canonical_value(&serde_json::json!({
            "package_version": later,
            "power": "a state that no release this build knows has",
            "a_member_of_a_later_release": 1,
        }))
        .expect("an answer that encodes");

        kr_protocol::wire::from_value::<HostInfoResult>(&answer)
            .expect_err("the whole answer cannot be read");
        assert_eq!(of_answer(&ParamsValue::new(answer)), Fit::Newer);
    }

    /// The narrow read takes the version alone and checks nothing else: a top-level member of an
    /// extension that was not negotiated fails the whole answer's check and does not stop the
    /// version from being read, and the failure of the whole read is of the shape's class, which the
    /// fit explains.
    #[test]
    fn the_version_is_read_beside_a_member_of_an_extension_that_was_not_negotiated() {
        let later = of_a_later_level();
        let answer = kr_cbor::to_canonical_value(&serde_json::json!({
            "package_version": later,
            "org.example.thermal": { "level": 1 },
        }))
        .expect("an answer that encodes");

        let refused = kr_protocol::wire::from_value::<HostInfoResult>(&answer)
            .expect_err("the whole answer cannot be read");
        assert_eq!(refused.rule(), "unnegotiated_extension", "{refused}");
        assert_eq!(of_answer(&ParamsValue::new(answer)), Fit::Newer);
        assert_eq!(explaining(Fit::Newer, &refused), Fit::Newer);
    }

    /// An answer that says no version reads unknown, and an answer of this build's own release
    /// reads the same.
    #[test]
    fn an_answer_with_no_version_reads_unknown() {
        let silent = kr_cbor::to_canonical_value(&serde_json::json!({ "power": "active" }))
            .expect("an answer that encodes");
        assert_eq!(of_answer(&ParamsValue::new(silent)), Fit::Unknown);

        let own = kr_cbor::to_canonical_value(&serde_json::json!({
            "package_version": PACKAGE_VERSION,
        }))
        .expect("an answer that encodes");
        assert_eq!(of_answer(&ParamsValue::new(own)), Fit::Same);

        let no_object = kr_cbor::to_canonical_value(&serde_json::json!([1, 2]))
            .expect("an answer that encodes");
        assert_eq!(of_answer(&ParamsValue::new(no_object)), Fit::Unknown);
    }

    /// A member that this build cannot read as a version reads unknown, whatever else it holds: it
    /// is never taken for a release at another level. Each form is a version of a later release
    /// that this build's type does not have, or no version at all.
    #[test]
    fn a_version_this_build_cannot_read_reads_unknown() {
        let later = of_a_later_level();
        for (what, member) in [
            ("text", serde_json::json!("0.99.0")),
            ("null", serde_json::Value::Null),
            (
                "a member this build does not know",
                serde_json::json!({
                    "major": later.major,
                    "minor": later.minor,
                    "patch": later.patch,
                    "build": 7,
                }),
            ),
            (
                "a number out of range",
                serde_json::json!({ "major": later.major, "minor": 70_000, "patch": 0 }),
            ),
            (
                "a member that is missing",
                serde_json::json!({ "major": later.major, "minor": later.minor }),
            ),
        ] {
            let answer = kr_cbor::to_canonical_value(&serde_json::json!({
                "package_version": member,
            }))
            .expect("an answer that encodes");
            assert_eq!(of_answer(&ParamsValue::new(answer)), Fit::Unknown, "{what}");
        }
    }

    /// What reads as the shape's class: the failures that say a member, a variant, an extension or a
    /// text that a closed enumeration holds is not known, and no other.
    #[test]
    fn only_a_shape_the_build_does_not_know_is_of_the_shape_class() {
        for shape in [
            kr_cbor::CborError::UnknownField {
                at: "Answer".to_owned(),
                field: "a".to_owned(),
            },
            kr_cbor::CborError::UnknownVariant {
                at: "Answer".to_owned(),
                tag: "kind".to_owned(),
                variant: "a".to_owned(),
            },
            kr_cbor::CborError::UnnegotiatedExtension {
                at: "Answer".to_owned(),
                extension: "a.b".to_owned(),
            },
            kr_cbor::CborError::UnknownValue,
        ] {
            assert!(of_shape(&shape), "{shape:?}");
        }
        for other in [
            kr_cbor::CborError::Deserialize {
                message: "invalid type".to_owned(),
            },
            kr_cbor::CborError::NonCanonical,
            kr_cbor::CborError::UnexpectedEnd { offset: 3 },
            kr_cbor::CborError::DuplicateKey {
                key: "a".to_owned(),
            },
        ] {
            assert!(!of_shape(&other), "{other:?}");
        }
    }

    /// The answer of `session.open` for a connection that acts under the pairing, as the type
    /// writes it.
    fn written_open_answer() -> CanonicalValue {
        use kr_protocol::ids::{EnvironmentId, GrantId};
        use kr_protocol::rights::ActionRight;
        use kr_protocol::scalars::{Nullable, Uuid};
        use kr_protocol::session::{OpenedVia, SessionOpenResult};

        kr_cbor::to_canonical_value(&SessionOpenResult::InForce {
            session: Box::new(Nullable::null()),
            environment_id: EnvironmentId::new(Uuid::from_bytes([1; 16])),
            grant_id: GrantId::new(Uuid::from_bytes([2; 16])),
            via: OpenedVia::Pairing,
            actions: std::iter::once(ActionRight::SessionView).collect(),
            includes_live_screen: false,
            history_from_ms: Nullable::null(),
            ends_at_ms: Nullable::null(),
        })
        .expect("an answer that encodes")
    }

    /// `value` with the text of every member named `via` replaced by `word`.
    fn with_via(value: &CanonicalValue, word: &str) -> CanonicalValue {
        match value {
            CanonicalValue::Map(map) => {
                let entries = map
                    .entries()
                    .iter()
                    .map(|(key, member)| match member {
                        CanonicalValue::Text(_) if key == "via" => {
                            (key.clone(), CanonicalValue::text(word))
                        }
                        other => (key.clone(), with_via(other, word)),
                    })
                    .collect();
                CanonicalValue::Map(
                    kr_cbor::CanonicalMap::from_sorted_entries(entries)
                        .expect("entries in their own order"),
                )
            }
            CanonicalValue::Array(items) => {
                CanonicalValue::Array(items.iter().map(|item| with_via(item, word)).collect())
            }
            other => other.clone(),
        }
    }

    /// A host of a later level answers the open in two ways that serde words alike: as an array of
    /// one text, which is no answer of this shape and is read as an answer that could not be read,
    /// and with a word that a closed enumeration of the answer does not have, which is a shape that
    /// this build does not know. Only the second carries the fit.
    #[test]
    fn an_answer_that_is_an_array_is_unread_and_a_later_word_is_an_unknown_shape() {
        use kr_protocol::session::SessionOpenResult;

        kr_protocol::wire::from_value::<SessionOpenResult>(&written_open_answer())
            .expect("a valid answer");
        let as_an_array = kr_cbor::to_canonical_value(&serde_json::json!(["paused"]))
            .expect("an answer that encodes");
        let error = kr_protocol::wire::from_value::<SessionOpenResult>(&as_an_array)
            .expect_err("an array is no answer to the open");
        let failure = unread(Fit::Newer, error);
        assert_eq!(failure.message, "the host's answer could not be read");
        assert_eq!(failure.version_fit, Fit::Unknown);

        let later_word = with_via(&written_open_answer(), "a_later_word");
        let error = kr_protocol::wire::from_value::<SessionOpenResult>(&later_word)
            .expect_err("a word that this build does not have");
        let failure = unread(Fit::Newer, error);
        assert_eq!(
            failure.message,
            "the host's answer holds something that this application does not know"
        );
        assert_eq!(failure.version_fit, Fit::Newer);
    }

    /// The words of an unread answer are true: a shape that this build does not know says so, and
    /// every other failure says that the answer could not be read. Neither holds anything of the
    /// answer, and the fit rides only with a failure of the shape's class from a host of another
    /// level.
    #[test]
    fn the_words_of_an_unread_answer_say_only_what_is_true_of_it() {
        let marker = "kr-marker-91b3";
        let shape = kr_cbor::CborError::UnknownField {
            at: "Answer".to_owned(),
            field: marker.to_owned(),
        };
        let typed = kr_cbor::CborError::Deserialize {
            message: format!("invalid type: string \"{marker}\""),
        };
        for fit in [Fit::Older, Fit::Newer, Fit::Same, Fit::Unknown] {
            let of_a_shape = unread(fit, shape.clone());
            assert_eq!(
                of_a_shape.message,
                "the host's answer holds something that this application does not know"
            );
            assert_eq!(
                of_a_shape.version_fit,
                if fit.differs() { fit } else { Fit::Unknown }
            );
            assert_eq!(
                of_a_shape.user_action,
                if fit.differs() { "update" } else { "nothing" },
                "{fit:?}: the advice to update rides only with a fit"
            );

            let of_a_type = unread(fit, typed.clone());
            assert_eq!(of_a_type.message, "the host's answer could not be read");
            assert_eq!(
                of_a_type.version_fit,
                Fit::Unknown,
                "{fit:?}: a failure that is not of the shape's class carries no fit"
            );
            assert_eq!(
                of_a_type.user_action, "nothing",
                "{fit:?}: and no advice to update"
            );
            for told in [&of_a_shape, &of_a_type] {
                assert!(!told.message.contains(marker), "{told:?}");
                assert!(!told.message.contains("canonical"), "{told:?}");
            }
        }
    }
}
