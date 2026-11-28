//! The host's desktop arrangement: which profile a session gets, what logout does to it, and the
//! desktop a worker is started in.
//!
//! The control daemon owns three facts about the desktop that no single session can answer.
//!
//! * **The default execution profile.** A host with a graphical login creates sessions in that
//!   desktop's own context, so a command in a new session can reach the screen the person is
//!   looking at. A host reached only over SSH, or installed without a graphical login, creates
//!   them in its headless user context. This is decided by asking the platform, not by the
//!   presentation the request chose: `--invisible` changes where a session is shown and nothing
//!   about where it runs.
//! * **What logout does.** A `desktop_bound` worker ends with its login session, on every
//!   platform. A `headless_user` worker survives logout only where the platform's per-user service
//!   manager does, and on Linux only when lingering has been enabled — which is an explicit
//!   choice, never a side effect of installing or of creating a session. [`persistence`] reports
//!   the answer for this host rather than assuming one.
//! * **The desktop a worker is started in.** On macOS and Windows the platform places a per-user
//!   job in the login session that started it. On Windows the starter then puts a headless worker
//!   on a desktop of its own, so that it inherits no access to the interactive one; that is not a
//!   boundary against a process of the same account, which can still open the interactive desktop
//!   by name. Linux does not place a job in a login session: a user service manager started at
//!   boot has no display, so the desktop variables a graphical session publishes are collected
//!   here and passed to the worker's own transient unit. That is the desktop-session agent path,
//!   and [`agent`] owns it.
//!
//! The power setting and the sleep assertion live in [`power`].

pub mod agent;
pub mod power;

use kr_protocol::desktop::{
    DesktopCapabilityReport, DesktopContext, LogoutPersistence, ProfilePersistence,
};
use kr_protocol::identity::{BootIdentity, WorkerProfile};
use kr_protocol::ids::{CapabilityRevision, EnvironmentId};

/// Whether the desktop reader that the daemon and the command line share holds the seam of a test
/// run's stand-in service manager. It exists only with the `testing` feature, which is wired to the
/// worker crate's own: a controller build with the feature and a reader without the seam does not
/// compile. The command line names it for the same reason.
#[cfg(feature = "testing")]
pub const READER_HOLDS_THE_STAND_IN_SEAM: bool = kr_worker::desktop::HOLDS_THE_STAND_IN_SEAM;

/// Reads the desktop this host's user currently has.
///
/// The reading is the worker crate's, because the desktop a worker runs in and the desktop the
/// daemon reports are the same desktop read the same way. A daemon that answered the question
/// differently from its workers would report a context no session was in.
#[must_use]
pub fn current(boot: BootIdentity) -> DesktopContext {
    kr_worker::desktop::context(WorkerProfile::DesktopBound, boot)
}

/// Where the control daemon reads the desktop from.
///
/// The platform in production; a case scripts it, so that a login that changes can be made to
/// happen and the daemon's reaction to it can be shown.
pub trait DesktopSource: Send + Sync {
    /// Reads the desktop this host has now.
    fn current(&self, boot: BootIdentity) -> DesktopContext;
}

/// The platform's own reading.
#[derive(Clone, Copy, Debug, Default)]
pub struct PlatformDesktop;

impl DesktopSource for PlatformDesktop {
    fn current(&self, boot: BootIdentity) -> DesktopContext {
        current(boot)
    }
}

/// Returns the profile this host creates sessions with when the request does not choose one.
///
/// A graphical login means the desktop's own context. Anything else — an SSH-only host, a
/// headless installation, a container — means the configured headless user context, because there
/// is no desktop to bind to and a session that claimed one would be claiming access it does not
/// have.
#[must_use]
pub fn default_profile(desktop: &DesktopContext) -> WorkerProfile {
    if desktop.is_desktop() && desktop.graphic_access {
        WorkerProfile::DesktopBound
    } else {
        WorkerProfile::HeadlessUser
    }
}

/// Builds the capability report for this host's desktop.
#[must_use]
pub fn capabilities(
    environment_id: EnvironmentId,
    desktop: DesktopContext,
    revision: CapabilityRevision,
) -> DesktopCapabilityReport {
    kr_worker::desktop::capability::report(environment_id, None, desktop, revision)
}

/// Reports what logout does to each execution profile on this host.
///
/// Both profiles are reported, in profile order, whichever one this host creates sessions with:
/// the answer for the other is what a person needs to choose between them.
///
/// The mechanism both answers name is the supervisor this host actually selected, because that is
/// what a logout acts on. The daemon selects it once, when it starts, so an answer built from what
/// the platform offers at the moment of the question could name a mechanism this daemon is not
/// using.
#[must_use]
pub fn persistence(supervisor: &'static str) -> Vec<ProfilePersistence> {
    vec![
        ProfilePersistence::new(
            WorkerProfile::DesktopBound,
            LogoutPersistence::EndsAtLogout,
            supervisor,
            "A desktop-bound session belongs to one graphical login. It survives losing every \
             attachment and it survives this daemon restarting; it does not survive the login \
             session ending, and it closes with reason desktop_lost when that happens.",
        ),
        headless_persistence(supervisor),
    ]
}

/// Reports what logout does to a headless worker on this platform, under the supervisor this host
/// selected.
#[must_use]
pub fn headless_persistence(supervisor: &'static str) -> ProfilePersistence {
    let (persistence, mechanism, detail) = platform::headless_persistence(supervisor);
    ProfilePersistence::new(WorkerProfile::HeadlessUser, persistence, mechanism, detail)
}

#[cfg(target_os = "macos")]
mod platform {
    use kr_protocol::desktop::LogoutPersistence;

    pub(super) fn headless_persistence(
        supervisor: &str,
    ) -> (LogoutPersistence, &'static str, &'static str) {
        super::macos_headless_words(supervisor)
    }
}

/// What a macOS daemon says of a headless worker's logout, for the supervisor it selected.
///
/// A Mac has three, and the answer names the one that is there rather than another:
///
/// - launchd, which puts a headless worker in the user's background domain. That domain holds no
///   graphical login's session and outlives that login, and how long it lasts after the user's
///   last session is the platform's own business: a user domain can be loaded without a logged-in
///   user at all, and nothing this host can read says which applies here. This host does not
///   establish that a process of the same account cannot still ask launchd for the graphical
///   domain either, so the answer says the lifetime is not established. A definite answer this
///   host has not established would be worse than none, because somebody would plan around it.
/// - The refusing supervisor of a daemon for which launchd did not confirm a domain when it
///   started. It starts no worker and no headless session itself, and the answer says so and points
///   at the doctor's `supervisor` check. A worker outlives the daemon, so the answer does not say
///   that no session exists.
/// - The detached process of a build made for tests. It keeps this daemon's launch context, and
///   what a logout does to it is the platform's own behaviour, so it is not established either. No
///   shipped build selects it.
#[cfg(any(target_os = "macos", all(test, target_os = "linux")))]
fn macos_headless_words(
    supervisor: &str,
) -> (
    kr_protocol::desktop::LogoutPersistence,
    &'static str,
    &'static str,
) {
    use kr_protocol::desktop::LogoutPersistence;

    if supervisor == crate::supervision::DETACHED_DESCRIPTION {
        return (
            LogoutPersistence::NotEstablished,
            "a detached process, reparented to the system's first process",
            "This daemon starts a session's worker as a detached process, which keeps this \
             daemon's launch context. What a logout does to that process is the platform's own \
             behaviour and this host does not claim to know it, so it is not established.",
        );
    }
    if supervisor == crate::supervision::domains::NO_DOMAIN_DESCRIPTION {
        return (
            LogoutPersistence::NotEstablished,
            "nothing, because this daemon starts no worker",
            "launchd did not confirm a domain for this user when this daemon started, so it \
             starts no worker and no headless session itself. The doctor's supervisor check \
             says what was found and names kr host restart.",
        );
    }
    (
        LogoutPersistence::NotEstablished,
        "launchd, a per-user job in the background domain",
        "A headless session's job is loaded into this user's background domain, which holds no \
         graphical login's session and outlives that login. This host does not establish that a \
         process of the same account cannot still ask launchd for the graphical domain, and how \
         long the background domain lasts after the user's last session is the platform's own \
         behaviour, which this host does not read, so what a logout does to a headless session \
         here is not established. Work that must outlive a logout with certainty needs a service \
         in the system's own domain, which is a separate execution context and an installation \
         step this host does not take.",
    )
}

#[cfg(target_os = "linux")]
mod platform {
    use kr_protocol::desktop::LogoutPersistence;

    /// Linux keeps a user's service manager after logout only when lingering is enabled.
    ///
    /// The setting is the user's own, it is enabled by an explicit choice, and this host never
    /// enables it as a side effect of installing itself or of creating a session.
    ///
    /// A daemon that selected the detached supervisor has no such setting to report either. That
    /// is reported as what it is rather than as a choice the person could make, because the
    /// daemon's workers are detached processes and what a logout does to them is the platform's
    /// own behaviour.
    pub(super) fn headless_persistence(
        supervisor: &str,
    ) -> (LogoutPersistence, &'static str, &'static str) {
        if supervisor == crate::supervision::DETACHED_DESCRIPTION {
            return (
                LogoutPersistence::NoServiceManager,
                "a detached process, reparented to the system's first process",
                "This daemon starts a session's worker as a detached process rather than as a \
                 service: it found no per-user service manager when it selected its supervisor. \
                 What a logout does to that process is the platform's own behaviour and this host \
                 does not claim to know it.",
            );
        }
        let (persistence, detail) = if super::agent::lingering(kr_ipc::paths::current_uid()) {
            (
                LogoutPersistence::SurvivesLogout,
                "Lingering is enabled for this user, so the user service manager keeps running \
                 after logout and a headless session with it.",
            )
        } else {
            (
                LogoutPersistence::AvailableByChoice,
                "The user service manager ends with the last login session unless lingering is \
                 enabled for this user. Enabling it is an explicit choice made outside a session; \
                 creating a session never enables it.",
            )
        };
        (persistence, "systemd, per-user service manager", detail)
    }
}

#[cfg(windows)]
mod platform {
    use kr_protocol::desktop::LogoutPersistence;

    /// Windows ends a session's processes when the user signs out.
    ///
    /// A worker is created by the starter of the environment's scheduled task, which runs in the
    /// user's own logon session, and it is stopped when that session ends. Running work across a
    /// sign-out needs a service under an account with the right to log on as a service, which is
    /// an explicit installation choice and a different execution context from the user's own.
    pub(super) fn headless_persistence(
        _supervisor: &str,
    ) -> (LogoutPersistence, &'static str, &'static str) {
        (
            LogoutPersistence::EndsAtLogout,
            "a process the environment's scheduled task starts in the user's own logon session",
            "A worker on this platform is created by the starter of the environment's scheduled \
             task, in the user's own logon session, and Windows ends that session's processes when \
             the user signs out, so a headless session here ends with the sign-out. Work that must \
             outlive it needs a service installed under an account granted the right to log on as \
             a service, which is a separate explicit choice.",
        )
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
mod platform {
    use kr_protocol::desktop::LogoutPersistence;

    /// A platform with no per-user service manager this host knows.
    pub(super) fn headless_persistence(
        _supervisor: &str,
    ) -> (LogoutPersistence, &'static str, &'static str) {
        (
            LogoutPersistence::NoServiceManager,
            "detached process",
            "This host has no per-user service manager, so a session's worker is a detached \
             process reparented to the system's first process. What a logout does to it is the \
             platform's own behaviour and this host does not claim to know it.",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kr_protocol::desktop::{
        ContainerEnvironment, DesktopAvailability, DesktopGenerationSource, DesktopSessionKind,
        DisplayServer,
    };
    use kr_protocol::identity::BootIdentitySource;
    use kr_protocol::ids::DesktopSessionId;
    use kr_protocol::scalars::{Bytes, Nullable, U64};

    fn context(desktop: bool) -> DesktopContext {
        DesktopContext {
            desktop_session_id: if desktop {
                Nullable::some(
                    DesktopSessionId::new("test:uid=1:session=1:generation=1:boot=00")
                        .expect("a name"),
                )
            } else {
                Nullable::null()
            },
            kind: if desktop {
                DesktopSessionKind::MacosSecuritySession
            } else {
                DesktopSessionKind::None
            },
            platform_session: if desktop {
                Nullable::some("1".to_owned())
            } else {
                Nullable::null()
            },
            login_generation: Nullable::some(U64::new(1)),
            generation_source: DesktopGenerationSource::MacosSessionCreator,
            os_user: "someone".to_owned(),
            uid: Nullable::some(U64::new(501)),
            boot_identity: BootIdentity {
                source: BootIdentitySource::MacosBootSessionUuid,
                value: Bytes::new(vec![1]),
            },
            graphic_access: desktop,
            remote: false,
            availability: if desktop {
                DesktopAvailability::Available
            } else {
                DesktopAvailability::Unknown
            },
            container: ContainerEnvironment::Host,
            display_server: if desktop {
                DisplayServer::Quartz
            } else {
                DisplayServer::None
            },
            compositor: Nullable::null(),
            worker_profile: WorkerProfile::DesktopBound,
        }
    }

    #[test]
    fn a_desktop_host_defaults_to_the_desktop_and_a_headless_one_to_its_user_context() {
        assert_eq!(
            default_profile(&context(true)),
            WorkerProfile::DesktopBound,
            "a host with a graphical login creates sessions in that desktop"
        );
        assert_eq!(
            default_profile(&context(false)),
            WorkerProfile::HeadlessUser,
            "a host with no graphical login has no desktop to bind to"
        );
    }

    /// KR-REQ-03.24: the answer for a headless worker is about the supervisor the daemon selected,
    /// whatever the platform offers at the moment it is asked. A daemon that started a detached
    /// process says so; one that selected the platform's own names that and not a detached
    /// process. A Linux host with no user service manager says it has none to ask. A Mac has
    /// launchd whichever supervisor its daemon chose, so it never says that: what a logout does to
    /// a detached process is not established.
    #[cfg(unix)]
    #[test]
    fn the_headless_answer_follows_the_supervisor_the_daemon_selected() {
        use crate::supervision::DETACHED_DESCRIPTION;

        let detached = headless_persistence(DETACHED_DESCRIPTION);
        assert_eq!(
            detached.persistence,
            if cfg!(target_os = "macos") {
                LogoutPersistence::NotEstablished
            } else {
                LogoutPersistence::NoServiceManager
            }
        );
        assert!(
            detached.mechanism().as_str().contains("detached"),
            "{}",
            detached.mechanism()
        );

        let own = headless_persistence("the platform's own service manager");
        assert_ne!(own.persistence, LogoutPersistence::NoServiceManager);
        assert!(
            !own.mechanism().as_str().contains("detached"),
            "{}",
            own.mechanism()
        );
    }

    /// KR-REQ-03.24: a Mac's headless answer is about the one of its three supervisors the daemon
    /// selected. It names that one and not another, it claims no lifetime, and launchd's words say
    /// what this host does not establish about a process of the same account.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_macs_headless_answer_names_the_supervisor_of_the_three_it_selected() {
        use crate::supervision::DETACHED_DESCRIPTION;
        use crate::supervision::domains::NO_DOMAIN_DESCRIPTION;

        let mechanisms = ["launchd", "detached", "nothing"];
        for (supervisor, own, claims) in [
            (
                "launchd, one bootstrapped job per session",
                "launchd",
                "does not establish that a process of the same account cannot still ask launchd \
                 for the graphical domain",
            ),
            (
                DETACHED_DESCRIPTION,
                "detached",
                "keeps this daemon's launch context",
            ),
            (NO_DOMAIN_DESCRIPTION, "nothing", "starts no worker"),
        ] {
            let (persistence, mechanism, detail) = macos_headless_words(supervisor);
            assert_eq!(persistence, LogoutPersistence::NotEstablished, "{own}");
            for other in mechanisms {
                assert_eq!(
                    mechanism.contains(other),
                    other == own,
                    "{own}: {mechanism}"
                );
            }
            assert!(detail.contains(claims), "{own}: {detail}");
            // A daemon that held a detached process did not look for a domain, and one whose
            // question went unanswered did not find that there was none.
            assert!(!detail.contains("found no"), "{own}: {detail}");
            // Workers outlive the daemon: one that an earlier daemon started can still be running
            // when this one starts none, so no answer says that a session cannot exist.
            for claim in ["session exists", "sessions exist", "cannot exist"] {
                assert!(!detail.contains(claim), "{own}: {detail}");
            }
        }
    }

    #[test]
    fn both_profiles_report_what_logout_does_to_them() {
        let reported = persistence("launchd, one job per session");
        assert_eq!(reported.len(), 2, "both profiles are reported");
        let bound = &reported[0];
        assert_eq!(bound.profile, WorkerProfile::DesktopBound);
        assert_eq!(bound.persistence, LogoutPersistence::EndsAtLogout);
        assert!(bound.detail().as_str().contains("desktop_lost"));
        let headless = &reported[1];
        assert_eq!(headless.profile, WorkerProfile::HeadlessUser);
        assert!(
            !headless.mechanism().as_str().is_empty(),
            "the answer names the service mechanism it is about"
        );
        assert!(
            headless.persistence != LogoutPersistence::SurvivesLogout
                || headless
                    .detail()
                    .as_str()
                    .to_lowercase()
                    .contains("lingering"),
            "a claim that a headless session survives logout says what makes it survive"
        );
    }
}
