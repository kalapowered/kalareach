//! Why a pairing attempt ended, as a person is told it.
//!
//! Section 10 asks for a known local configuration error, an unreachable service, an expired
//! invitation, a denied approval and exhausted attempts to be told apart, for an authentication
//! failure to stay ambiguous, and for nothing to become a cheap answer to whether a locator
//! exists. What an outcome may claim depends on how far the attempt got, because the evidence
//! changes on the way: before the host has spoken, a closed room says nothing about the
//! invitation; before the host's confirmation tag verifies, what the host reported travelled
//! through a relay nothing authenticates; afterwards it is the host's own word.
//!
//! [`FailureKind`] is the whole vocabulary. An interface holds the words for each kind, so they can
//! be localised; this module holds which kind an outcome is.

use kr_protocol::error::ErrorCode;
use kr_protocol::pairing::PairingConsumedReason;
use serde::{Serialize, Serializer};

use crate::services::{Alternatives, RelayRefusal};
use crate::shown::{Said, Shown};

/// Which of the outcomes a person is told apart an attempt ended with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(into = "String")]
pub enum FailureKind {
    /// The code is not ten characters of the pairing alphabet.
    Malformed,
    /// This device has used its five tries with this code.
    DeviceTriesUsed,
    /// The pairing service could not be reached, or could not serve this attempt now.
    ServiceUnreachable,
    /// The origin answered, and does not serve pairing: the device's configuration to fix.
    ServiceNotPairing,
    /// The room ended the attempt before any host spoke, which says nothing about the invitation.
    NoHostAnswered,
    /// The code, the origin or the peer was wrong; which of them is not knowable.
    NotAuthenticated,
    /// The host reports that too many wrong codes were tried, so it ended the invitation.
    HostTriesUsed,
    /// The host reports that the invitation expired.
    Expired,
    /// The host did not finish the exchange within the attempt's own deadline.
    TimedOut,
    /// The attempt ended for a reason the evidence does not let a person act on more precisely.
    DidNotFinish,
    /// The owner declined this device.
    Declined,
    /// The owner withdrew the invitation.
    Withdrawn,
    /// The host restarted before pairing finished.
    HostRestarted,
    /// Another device already holds the invitation, awaiting approval.
    AnotherDeviceWaiting,
    /// The host could not be reached over the network.
    HostUnreachable,
    /// The relay this device would reach the host through is the managed service's, and the service
    /// has no free capacity to admit this device through it now: not a failure of the host.
    RelayCapacity {
        /// The device's own wait, in seconds, until it asks the service again.
        retry_after_seconds: u64,
    },
    /// The relay this device would reach the host through is the managed service's, and the service
    /// failed on its side when it was asked to admit this device through it: not a failure of the
    /// host, and not a refusal for want of capacity.
    RelayFault {
        /// The device's own wait, in seconds, until it asks the service again.
        retry_after_seconds: u64,
    },
    /// The signed release matrix lists no tier for this build, so the device asks the managed
    /// service for nothing while the gate is closed: not a failure of the host, and not the
    /// service's refusal. It holds no wait, because it ends when the matrix is read again and lists
    /// the build.
    ReleaseSkew,
    /// The host did not match its invitation, so nothing was sent to it.
    HostMismatch,
    /// This device is already paired with the host the invitation is for.
    AlreadyPaired,
    /// What was read is not a KalaReach invitation.
    NotAnInvitation,
    /// The invitation is of a version this release does not read.
    NewerInvitation,
    /// The pasteboard holds no invitation.
    NothingToPaste,
    /// The camera is not allowed to this application, so a code cannot be scanned.
    CameraDenied,
    /// The picture the person chose shows no QR code.
    NoCodeFound,
    /// The camera could not be started, or the picture could not be opened.
    ReaderFailed,
    /// This device could not keep its pairing records safely, so it stopped.
    StoreFailed,
    /// The host may have approved this device while it could not ask, and that cannot be
    /// confirmed now.
    ApprovalUnknown,
    /// The pairing was removed from this device before the attempt finished, and no record of the
    /// host stands in its place: nothing of this attempt stands.
    PairingRemoved,
    /// A newer pairing of the same host replaced this pairing's record before the attempt finished:
    /// this device is paired with the host, by the newer pairing, and nothing of this attempt stands.
    PairedAgain,
    /// A newer pairing was started on this device before this attempt finished, so this attempt
    /// recorded nothing: the newer pairing's record and attempt file stand.
    NewerPairingStarted,
}

impl FailureKind {
    /// The device's own wait, in seconds, until it asks the managed relay service again: held by the
    /// two kinds that the service's answer explains, and by no other.
    #[must_use]
    pub const fn retry_after_seconds(self) -> Option<u64> {
        match self {
            Self::RelayCapacity {
                retry_after_seconds,
            }
            | Self::RelayFault {
                retry_after_seconds,
            } => Some(retry_after_seconds),
            // `ReleaseSkew` holds no wait on purpose: the gate is read live and ends it.
            _ => None,
        }
    }
}

impl Said for FailureKind {
    fn said(&self) -> Shown {
        Shown::said(match self {
            Self::Malformed => "Malformed",
            Self::DeviceTriesUsed => "DeviceTriesUsed",
            Self::ServiceUnreachable => "ServiceUnreachable",
            Self::ServiceNotPairing => "ServiceNotPairing",
            Self::NoHostAnswered => "NoHostAnswered",
            Self::NotAuthenticated => "NotAuthenticated",
            Self::HostTriesUsed => "HostTriesUsed",
            Self::Expired => "Expired",
            Self::TimedOut => "TimedOut",
            Self::DidNotFinish => "DidNotFinish",
            Self::Declined => "Declined",
            Self::Withdrawn => "Withdrawn",
            Self::HostRestarted => "HostRestarted",
            Self::AnotherDeviceWaiting => "AnotherDeviceWaiting",
            Self::HostUnreachable => "HostUnreachable",
            Self::RelayCapacity { .. } => "RelayCapacity",
            Self::RelayFault { .. } => "RelayFault",
            Self::ReleaseSkew => "ReleaseSkew",
            Self::HostMismatch => "HostMismatch",
            Self::AlreadyPaired => "AlreadyPaired",
            Self::NotAnInvitation => "NotAnInvitation",
            Self::NewerInvitation => "NewerInvitation",
            Self::NothingToPaste => "NothingToPaste",
            Self::CameraDenied => "CameraDenied",
            Self::NoCodeFound => "NoCodeFound",
            Self::ReaderFailed => "ReaderFailed",
            Self::StoreFailed => "StoreFailed",
            Self::ApprovalUnknown => "ApprovalUnknown",
            Self::PairingRemoved => "PairingRemoved",
            Self::PairedAgain => "PairedAgain",
            Self::NewerPairingStarted => "NewerPairingStarted",
        })
    }
}

impl From<FailureKind> for String {
    /// The name a kind is sent as: the name [`Said::said`] gives it, in snake case (lower case, with
    /// an underscore before each capital but the first).
    fn from(kind: FailureKind) -> Self {
        let mut name = Self::new();
        for (index, letter) in kind.said().as_str().chars().enumerate() {
            if index > 0 && letter.is_ascii_uppercase() {
                name.push('_');
            }
            name.push(letter.to_ascii_lowercase());
        }
        name
    }
}

/// How an attempt ended, with the tries this device has left when the attempt was charged.
///
/// `detail` says what happened in terms a log can keep. It is a [`Shown`], so it never holds a
/// secret or anything a host, a service, a store or a payload wrote, and an interface shows the
/// kind's own words rather than it.
///
/// A failure that the managed relay service's answer explains has one of two kinds, and each holds
/// the device's own wait, in seconds, until it asks the service again, so that neither can be made
/// without it. For lack of capacity the failure also carries the paths that still work, each as the
/// service wrote it. A failure that the release gate explains is a third kind,
/// [`FailureKind::ReleaseSkew`]: it holds no wait, and carries the paths the signed release matrix
/// names, each in this client's own words. The paths are absent from what an interface is sent when
/// there are none. Nothing is made up for any of them: an interface shows each path as given, the
/// service's text as the service wrote it and this client's words as this client wrote them, or not
/// at all.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(into = "Sent")]
pub struct PairingFailure {
    /// Which outcome it was.
    pub kind: FailureKind,
    /// How many tries this device has left with the code, when the attempt was charged.
    pub tries_left: Option<u32>,
    /// The paths that still work, as the managed relay service named them, or in this client's own
    /// words for a release skew, when there are any.
    pub alternatives: Alternatives,
    /// Whether the attempt failed after the host had locked its invitation to it, so that the
    /// invitation can no longer be used and the same code or text, brought in again, is refused. Only
    /// an attempt that was under way through a rendezvous service, and failed on the way to the host,
    /// says so: an attempt that never reached the host, a direct invitation whose dial was lost, and
    /// one that was resumed after a restart do not. Sent only when it is true.
    pub invitation_spent: bool,
    /// What happened, for a log.
    pub detail: Shown,
}

/// What an interface is sent of a failure: the failure without its detail, and with the wait that
/// its kind holds, when it holds one. The wait is not a member of the failure, so it cannot differ
/// from the kind's. It is at most a day, by the cache's own cap on a delay, and an interface caps
/// what it says all the same and never makes a timer from it.
#[derive(Serialize)]
struct Sent {
    kind: FailureKind,
    tries_left: Option<u32>,
    #[serde(
        skip_serializing_if = "Alternatives::is_empty",
        serialize_with = "as_received"
    )]
    alternatives: Alternatives,
    #[serde(skip_serializing_if = "Option::is_none")]
    retry_after_seconds: Option<u64>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    invitation_spent: bool,
}

impl From<PairingFailure> for Sent {
    fn from(failure: PairingFailure) -> Self {
        Self {
            kind: failure.kind,
            tries_left: failure.tries_left,
            alternatives: failure.alternatives,
            retry_after_seconds: failure.kind.retry_after_seconds(),
            invitation_spent: failure.invitation_spent,
        }
    }
}

/// Writes each path as given, which is the service's text for a path the service named and this
/// client's words for a release skew's, and nothing else.
fn as_received<S: Serializer>(
    alternatives: &Alternatives,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    let items = alternatives.as_given();
    serializer.collect_seq(items.iter().map(Shown::as_str))
}

impl PairingFailure {
    /// A failure of `kind`, with `detail` for a log.
    #[must_use]
    pub fn new(kind: FailureKind, detail: impl Into<Shown>) -> Self {
        Self {
            kind,
            tries_left: None,
            alternatives: Alternatives::none(),
            invitation_spent: false,
            detail: detail.into(),
        }
    }

    /// The failure of a dial that the managed relay service's standing answer, or the release gate,
    /// held back. Capacity keeps the paths the service named; a fault of the service keeps no path,
    /// since the service named none; a release skew keeps the paths the signed release matrix names,
    /// in this client's words. Capacity and a fault keep the device's own wait, and a skew holds none.
    #[must_use]
    pub fn of_relay(refusal: RelayRefusal) -> Self {
        match refusal {
            RelayRefusal::Capacity {
                alternatives,
                retry_after_seconds,
            } => Self {
                alternatives,
                ..Self::new(
                    FailureKind::RelayCapacity {
                        retry_after_seconds,
                    },
                    "the managed relay has no free capacity to admit this device now",
                )
            },
            RelayRefusal::Fault {
                retry_after_seconds,
            } => Self::new(
                FailureKind::RelayFault {
                    retry_after_seconds,
                },
                "the managed relay service could not admit this device now",
            ),
            RelayRefusal::ReleaseSkew { alternatives } => Self {
                alternatives,
                ..Self::new(
                    FailureKind::ReleaseSkew,
                    "the release matrix lists no tier for this build",
                )
            },
        }
    }

    /// The same failure, marked as one that came after the host had locked the invitation to the
    /// attempt.
    #[must_use]
    pub const fn with_invitation_spent(mut self) -> Self {
        self.invitation_spent = true;
        self
    }

    /// The same failure, with the tries this device has left.
    #[must_use]
    pub const fn with_tries(mut self, tries_left: Option<u32>) -> Self {
        self.tries_left = tries_left;
        self
    }

    /// The same failure, with `tries_left` when it does not say already. An attempt that was
    /// charged shows the tries left however it ended.
    #[must_use]
    pub const fn or_tries(mut self, tries_left: Option<u32>) -> Self {
        if self.tries_left.is_none() {
            self.tries_left = tries_left;
        }
        self
    }
}

impl Said for PairingFailure {
    fn said(&self) -> Shown {
        crate::shown!("{}: {}", self.kind.said(), self.detail)
    }
}

crate::display_as_said!(PairingFailure);
crate::debug_as_display!(PairingFailure);

impl std::error::Error for PairingFailure {}

/// What a host's refusal says, once the host's word can be trusted.
///
/// A candidate that holds the invitation learns how it ended through `pair.status`, which names
/// the reason; a refusal carries only its code, and a rejection covers an owner's decision, a
/// withdrawal and another device holding the invitation alike, so it says no more than that the
/// attempt did not finish.
#[must_use]
pub fn refused_by_host(code: ErrorCode, direct: bool) -> FailureKind {
    match code {
        ErrorCode::PairingAuthFailed => FailureKind::NotAuthenticated,
        ErrorCode::PairingAttemptsExhausted if !direct => FailureKind::HostTriesUsed,
        ErrorCode::PairingExpired => FailureKind::Expired,
        _ => FailureKind::DidNotFinish,
    }
}

/// What a consumed invitation's reason means for the device that held it.
#[must_use]
pub const fn consumed(reason: PairingConsumedReason) -> FailureKind {
    match reason {
        PairingConsumedReason::Denied => FailureKind::Declined,
        PairingConsumedReason::Expired => FailureKind::Expired,
        PairingConsumedReason::Cancelled => FailureKind::Withdrawn,
        PairingConsumedReason::AttemptsExhausted => FailureKind::HostTriesUsed,
        PairingConsumedReason::HostRestarted => FailureKind::HostRestarted,
        PairingConsumedReason::EndpointPaired => FailureKind::DidNotFinish,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// KR-REQ-10.19: an authentication failure stays one ambiguous kind, and the host's own
    /// reasons map to the kinds a person can act on.
    #[test]
    fn a_hosts_word_maps_to_what_a_person_can_act_on() {
        assert_eq!(
            refused_by_host(ErrorCode::PairingAuthFailed, false),
            FailureKind::NotAuthenticated
        );
        assert_eq!(
            refused_by_host(ErrorCode::PairingAttemptsExhausted, false),
            FailureKind::HostTriesUsed
        );
        assert_eq!(
            refused_by_host(ErrorCode::PairingExpired, true),
            FailureKind::Expired
        );
        assert_eq!(
            refused_by_host(ErrorCode::PairingRejected, false),
            FailureKind::DidNotFinish
        );
        assert_eq!(
            consumed(PairingConsumedReason::Denied),
            FailureKind::Declined
        );
        assert_eq!(
            consumed(PairingConsumedReason::Cancelled),
            FailureKind::Withdrawn
        );
        assert_eq!(
            consumed(PairingConsumedReason::HostRestarted),
            FailureKind::HostRestarted
        );
    }

    /// An interface reads a kind by its name, so each kind is sent under the name it has always had,
    /// whatever it holds.
    #[test]
    fn every_kind_is_sent_under_its_name() {
        let kinds = [
            (FailureKind::Malformed, "malformed"),
            (FailureKind::DeviceTriesUsed, "device_tries_used"),
            (FailureKind::ServiceUnreachable, "service_unreachable"),
            (FailureKind::ServiceNotPairing, "service_not_pairing"),
            (FailureKind::NoHostAnswered, "no_host_answered"),
            (FailureKind::NotAuthenticated, "not_authenticated"),
            (FailureKind::HostTriesUsed, "host_tries_used"),
            (FailureKind::Expired, "expired"),
            (FailureKind::TimedOut, "timed_out"),
            (FailureKind::DidNotFinish, "did_not_finish"),
            (FailureKind::Declined, "declined"),
            (FailureKind::Withdrawn, "withdrawn"),
            (FailureKind::HostRestarted, "host_restarted"),
            (FailureKind::AnotherDeviceWaiting, "another_device_waiting"),
            (FailureKind::HostUnreachable, "host_unreachable"),
            (
                FailureKind::RelayCapacity {
                    retry_after_seconds: 7,
                },
                "relay_capacity",
            ),
            (
                FailureKind::RelayFault {
                    retry_after_seconds: 0,
                },
                "relay_fault",
            ),
            (FailureKind::ReleaseSkew, "release_skew"),
            (FailureKind::HostMismatch, "host_mismatch"),
            (FailureKind::AlreadyPaired, "already_paired"),
            (FailureKind::NotAnInvitation, "not_an_invitation"),
            (FailureKind::NewerInvitation, "newer_invitation"),
            (FailureKind::NothingToPaste, "nothing_to_paste"),
            (FailureKind::CameraDenied, "camera_denied"),
            (FailureKind::NoCodeFound, "no_code_found"),
            (FailureKind::ReaderFailed, "reader_failed"),
            (FailureKind::StoreFailed, "store_failed"),
            (FailureKind::ApprovalUnknown, "approval_unknown"),
            (FailureKind::PairingRemoved, "pairing_removed"),
            (FailureKind::NewerPairingStarted, "newer_pairing_started"),
            (FailureKind::PairedAgain, "paired_again"),
        ];
        assert_eq!(kinds.len(), 31);
        for (kind, name) in kinds {
            let sent = serde_json::to_value(PairingFailure::new(kind, "a kind")).expect("ok");
            assert_eq!(sent["kind"], serde_json::json!(name), "{name}");
            assert_eq!(
                sent.get("retry_after_seconds")
                    .and_then(serde_json::Value::as_u64),
                kind.retry_after_seconds(),
                "{name}"
            );
        }
    }

    /// A failure's detail is for a log: it never reaches what an interface is sent.
    #[test]
    fn the_detail_stays_out_of_what_an_interface_reads() {
        let failure = PairingFailure::new(
            FailureKind::HostMismatch,
            "the live peer was another endpoint",
        )
        .with_tries(Some(3));
        let sent = serde_json::to_value(&failure).expect("serialises");
        assert_eq!(
            sent,
            serde_json::json!({"kind": "host_mismatch", "tries_left": 3})
        );
    }

    /// A failure says its kind and its detail, in its `Display` and in its `Debug` alike.
    #[test]
    fn a_failure_says_its_kind_and_its_detail() {
        let failure = PairingFailure::new(
            FailureKind::HostMismatch,
            "the live peer was another endpoint",
        );
        assert_eq!(
            failure.to_string(),
            "HostMismatch: the live peer was another endpoint"
        );
        assert_eq!(
            format!("{failure:?}"),
            "PairingFailure(\"HostMismatch: the live peer was another endpoint\")"
        );
    }

    /// KR-REQ-17.48: a failure that the managed relay service's answer explains carries the device's
    /// own wait, and for want of capacity the paths the service named, each as it wrote it, and says
    /// nothing it did not. A fault of the service is its own kind, and carries no path.
    #[test]
    fn kr_req_17_48_a_failure_of_the_relay_service_carries_what_it_named() {
        let named = || {
            Alternatives::named(vec![
                "A path that this build has never heard of.".to_owned(),
                "Another path, in the service's words.".to_owned(),
            ])
        };
        let sent = |refusal| serde_json::to_value(PairingFailure::of_relay(refusal)).expect("ok");

        assert_eq!(
            sent(RelayRefusal::Capacity {
                alternatives: named(),
                retry_after_seconds: 90,
            }),
            serde_json::json!({
                "kind": "relay_capacity",
                "tries_left": null,
                "alternatives": [
                    "A path that this build has never heard of.",
                    "Another path, in the service's words."
                ],
                "retry_after_seconds": 90,
            })
        );
        assert_eq!(
            sent(RelayRefusal::Fault {
                retry_after_seconds: 30
            }),
            serde_json::json!({
                "kind": "relay_fault",
                "tries_left": null,
                "retry_after_seconds": 30,
            })
        );
    }

    /// KR-REQ-17.46: a release skew is its own kind, sent with the paths that still work in the
    /// words the page shows for each and with no wait; with no path the member is absent.
    #[test]
    fn a_release_skew_failure_is_sent_with_its_paths_in_the_pages_words_and_no_wait() {
        use crate::services::Alternative;
        use crate::services::alternatives::OwnPath;

        let sent = |alternatives| {
            serde_json::to_value(PairingFailure::of_relay(RelayRefusal::ReleaseSkew {
                alternatives,
            }))
            .expect("ok")
        };

        assert_eq!(
            sent(Alternatives::own([
                OwnPath::DirectConnection,
                OwnPath::OwnRelay,
                OwnPath::OwnDiscoveryServer,
            ])),
            serde_json::json!({
                "kind": "release_skew",
                "tries_left": null,
                "alternatives": [
                    Alternative::DirectConnection.words(),
                    Alternative::OwnRelay.words(),
                    OwnPath::OwnDiscoveryServer.words(),
                ],
            })
        );
        assert_eq!(
            sent(Alternatives::none()),
            serde_json::json!({"kind": "release_skew", "tries_left": null})
        );
    }

    /// KR-REQ-10.19: a failure says that its invitation is spent only when it is, and sends nothing
    /// otherwise.
    #[test]
    fn a_failure_says_its_invitation_is_spent_only_when_it_is() {
        let sent = |failure: PairingFailure| serde_json::to_value(failure).expect("ok");
        let unreachable = || PairingFailure::new(FailureKind::HostUnreachable, "the dial was lost");
        assert_eq!(
            sent(unreachable()),
            serde_json::json!({"kind": "host_unreachable", "tries_left": null})
        );
        assert_eq!(
            sent(unreachable().with_invitation_spent()),
            serde_json::json!({
                "kind": "host_unreachable",
                "tries_left": null,
                "invitation_spent": true
            })
        );
    }
}
