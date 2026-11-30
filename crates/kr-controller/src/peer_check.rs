//! The doctor's line about whether a Windows host's sessions can name the process at the other end
//! of a gateway's socket.
//!
//! A gateway's socket admits a program by the process the system names at its other end, so a
//! host whose system cannot name one serves no gateway, and a command integration that needs a
//! gateway runs without it, as typed. Each worker asks once, at its start, and states the class of
//! what it found in the report it makes to the daemon that started it. The line is made from what
//! the workers stated and from nothing the daemon asks of the system itself: a daemon's own answer
//! is not a worker's, and a worker that stated nothing is not known to have passed or failed.
//!
//! A worker states its answer once, so a daemon that starts again, which is never sent a report,
//! reads every worker it adopts as not known until that worker's session ends and a new one
//! starts. A worker whose check did not end within its bound, did not start or stopped without an
//! answer states nothing either, to the daemon that started it too. Not known reads as Ok and
//! never as a warning, so a restart raises nothing.
//!
//! The doctor names the check and its class only. It carries nothing a worker wrote: the class is
//! a closed set of the protocol, and every word here is a literal of this source.

use kr_protocol::hostinfo::export::Sentence;
use kr_protocol::hostinfo::{DoctorCheck, DoctorStatus};
use kr_protocol::worker::GatewayPeerCheck;

/// The check's stable identifier.
const ID: &str = "gateway-peer-check";

/// What the check examines.
const TITLE: &str = "Whether sessions on this Windows host can name a gateway socket's peer";

/// The classes a worker states when its check did not pass, in the order the line names them, each
/// with what it says in the line.
const REFUSALS: [(GatewayPeerCheck, &str); 5] = [
    (
        GatewayPeerCheck::CallFailed,
        "the control call that names the process at the other end of a Unix-domain socket \
         (SIO_AF_UNIX_GETPEERPID) failed",
    ),
    (
        GatewayPeerCheck::NamesNoProcess,
        "the control call that names the process at the other end of a Unix-domain socket \
         (SIO_AF_UNIX_GETPEERPID) answered and named no process",
    ),
    (
        GatewayPeerCheck::NamesOtherProcess,
        "the control call that names the process at the other end of a Unix-domain socket \
         (SIO_AF_UNIX_GETPEERPID) named a process other than the one that connected",
    ),
    (
        GatewayPeerCheck::ProbeNotMade,
        "the check a worker makes at its start could not set up the socket it asks with",
    ),
    (
        GatewayPeerCheck::Other,
        "the check a worker makes at its start failed in a way it does not class",
    ),
];

/// What a refusal asks of the host, where one is stated.
const REMEDY: &str = "A gateway is served only in a session whose check passed: update Windows to a \
                      build that names the process at the other end of a Unix-domain socket, or, \
                      where the check could not set up its socket, give the account a short \
                      temporary folder it can write in. A new session asks again.";

/// The doctor's check of the peer check the workers stated, or none where there is nothing to say:
/// a host that is not a Windows host, or one with no running session.
///
/// `workers` holds, for each running session's worker, the class it stated in its ready report, or
/// nothing where it stated none. A refusal in any is a warning, one clause for each class with the
/// count of sessions that stated it. A worker that stated nothing is not known to have refused, so
/// it is counted as not known and is never a warning.
#[must_use]
pub fn check(windows: bool, workers: &[Option<GatewayPeerCheck>]) -> Option<DoctorCheck> {
    if !windows || workers.is_empty() {
        return None;
    }
    let count = |wanted: Option<GatewayPeerCheck>| {
        workers.iter().filter(|stated| **stated == wanted).count() as u64
    };
    let passed = count(Some(GatewayPeerCheck::Passed));
    let unknown = count(None);
    let mut detail = Sentence::new();
    let mut refused = false;
    for (class, words) in REFUSALS {
        let sessions = count(Some(class));
        if sessions == 0 {
            continue;
        }
        detail = detail
            .stated(if refused { "; " } else { "" })
            .stated(words)
            .stated(", in ")
            .number(sessions)
            .stated(" of the running sessions");
        refused = true;
    }
    if refused {
        detail = detail
            .stated(", so a command integration that needs a gateway runs without it, as typed");
    }
    let mut stated_before = refused;
    if passed > 0 {
        detail = detail
            .stated(if stated_before { "; the" } else { "The" })
            .stated(" check a worker makes at its start passed in ")
            .number(passed)
            .stated(" of the running sessions");
        stated_before = true;
    }
    if unknown > 0 {
        detail = detail
            .stated(if stated_before {
                "; it"
            } else {
                "The check a worker makes at its start"
            })
            .stated(" is not known in ")
            .number(unknown)
            .stated(
                " of the running sessions, since a worker states it once, to the daemon that \
                 started it, and states nothing when its check did not end within its bound, \
                 did not start or stopped without an answer",
            );
    }
    Some(DoctorCheck::new(
        ID,
        TITLE,
        if refused {
            DoctorStatus::Warning
        } else {
            DoctorStatus::Ok
        },
        detail,
        refused.then_some(REMEDY),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The classes a worker states when its check did not pass, each with words only its line has.
    const REFUSED: [(GatewayPeerCheck, &str); 5] = [
        (
            GatewayPeerCheck::CallFailed,
            "(SIO_AF_UNIX_GETPEERPID) failed",
        ),
        (
            GatewayPeerCheck::NamesNoProcess,
            "(SIO_AF_UNIX_GETPEERPID) answered and named no process",
        ),
        (
            GatewayPeerCheck::NamesOtherProcess,
            "(SIO_AF_UNIX_GETPEERPID) named a process other than the one that connected",
        ),
        (
            GatewayPeerCheck::ProbeNotMade,
            "could not set up the socket it asks with",
        ),
        (GatewayPeerCheck::Other, "failed in a way it does not class"),
    ];

    /// What the line says of a host whose worker's system names the peer.
    const PASSED: &str = "check a worker makes at its start passed in ";

    /// What the line says of a worker that stated nothing.
    const NOT_KNOWN: &str = " is not known in ";

    /// Why a worker stated nothing, in both of its causes: it states its check once, to the daemon
    /// that started it, and it states nothing when its check did not end.
    const NOT_KNOWN_WHY: &str = "since a worker states it once, to the daemon that started it, \
         and states nothing when its check did not end within its bound, did not start or \
         stopped without an answer";

    fn line(workers: &[Option<GatewayPeerCheck>]) -> DoctorCheck {
        check(true, workers).expect("a Windows host with a running session has a line")
    }

    /// Each refusal a worker states is a warning that names the check and its class in this
    /// source's own words, says that a command integration that needs a gateway runs as typed, and
    /// gives a remedy. It names no other class, says nothing of passing, and is not "not known".
    #[test]
    fn the_doctor_names_a_missing_peer_check() {
        for (class, words) in REFUSED {
            let found = line(&[Some(class)]);
            assert_eq!(found.id(), "gateway-peer-check");
            assert_eq!(found.status, DoctorStatus::Warning, "{class:?}");
            let detail = found.detail();
            assert!(detail.contains(words), "{class:?}: {detail}");
            assert!(
                detail.contains(", in 1 of the running sessions"),
                "{class:?}: {detail}"
            );
            assert!(
                detail.ends_with(
                    ", so a command integration that needs a gateway runs without it, as typed"
                ),
                "{class:?}: {detail}"
            );
            assert!(!detail.contains(PASSED), "{class:?}: {detail}");
            assert!(!detail.contains(NOT_KNOWN), "{class:?}: {detail}");
            for (other, other_words) in REFUSED {
                assert_eq!(
                    detail.contains(other_words),
                    other == class,
                    "{class:?} names {other:?}'s words or leaves out its own: {detail}"
                );
            }
            let remedy = found
                .remedy()
                .unwrap_or_else(|| panic!("{class:?}: a refusal carries a remedy"));
            assert!(
                remedy.starts_with("A gateway is served only in a session whose check passed: "),
                "{class:?}: the remedy promises nothing a pass does not do at this head: {remedy}"
            );
            assert!(
                !remedy.contains("until a session's check passes"),
                "{class:?}: {remedy}"
            );
            assert!(remedy.ends_with("A new session asks again."), "{remedy}");
        }
    }

    /// A worker that stated nothing is not known to have refused: the line is Ok, says it is not
    /// known, claims no pass, and carries no remedy. A daemon that started again is sent no report
    /// by the workers it adopts, so all of its workers read this way and nothing is raised.
    #[test]
    fn a_report_without_it_reads_as_unknown_for_a_windows_worker() {
        let found = line(&[None, None]);
        assert_eq!(found.status, DoctorStatus::Ok);
        let detail = found.detail();
        assert_eq!(
            detail,
            format!(
                "The check a worker makes at its start is not known in 2 of the running \
                 sessions, {NOT_KNOWN_WHY}"
            ),
            "the whole line names the count and both causes of a worker that states nothing"
        );
        assert!(!detail.contains("passed"), "{detail}");
        for (_, words) in REFUSED {
            assert!(!detail.contains(words), "{detail}");
        }
        assert_eq!(found.remedy(), None);
    }

    /// Every session passed: Ok, the count of sessions, nothing of a refusal or of not knowing.
    #[test]
    fn a_host_whose_sessions_all_passed_reads_ok() {
        let found = line(&[
            Some(GatewayPeerCheck::Passed),
            Some(GatewayPeerCheck::Passed),
        ]);
        assert_eq!(found.status, DoctorStatus::Ok);
        assert_eq!(
            found.detail(),
            "The check a worker makes at its start passed in 2 of the running sessions"
        );
        assert_eq!(found.remedy(), None);
    }

    /// With no running session, or on a host that is not a Windows host, the doctor has no line:
    /// there is nothing a worker could have stated, and the check is not about this host.
    #[test]
    fn no_line_without_a_worker_and_none_on_unix() {
        assert_eq!(check(true, &[]), None);
        assert_eq!(check(false, &[]), None);
        assert_eq!(
            check(
                false,
                &[
                    Some(GatewayPeerCheck::CallFailed),
                    Some(GatewayPeerCheck::Passed),
                    None
                ]
            ),
            None
        );
    }

    /// A mixed set names each class once with its count, in the order of the table, then the
    /// sessions that passed, then those not known; any refusal makes it a warning.
    #[test]
    fn a_mixed_set_names_each_class_once_with_its_count() {
        let found = line(&[
            Some(GatewayPeerCheck::NamesNoProcess),
            Some(GatewayPeerCheck::CallFailed),
            None,
            Some(GatewayPeerCheck::Passed),
            Some(GatewayPeerCheck::CallFailed),
            None,
            None,
        ]);
        assert_eq!(found.status, DoctorStatus::Warning);
        assert_eq!(
            found.detail(),
            "the control call that names the process at the other end of a Unix-domain socket \
             (SIO_AF_UNIX_GETPEERPID) failed, in 2 of the running sessions; the control call that \
             names the process at the other end of a Unix-domain socket (SIO_AF_UNIX_GETPEERPID) \
             answered and named no process, in 1 of the running sessions, so a command \
             integration that needs a gateway runs without it, as typed; the check a worker makes \
             at its start passed in 1 of the running sessions; it is not known in 3 of the running \
             sessions, since a worker states it once, to the daemon that started it, and states \
             nothing when its check did not end within its bound, did not start or stopped \
             without an answer"
        );
        assert!(found.remedy().is_some());
    }
}
