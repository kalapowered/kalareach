//! Where launchd lets this daemon put a job, and what it does when it cannot.
//!
//! A Mac has two domains a user's job can be bootstrapped into: the graphical one, `gui/<uid>`,
//! which is the user's Aqua login, and the background one, `user/<uid>`, which is the same user
//! without it. `launchctl print <domain>` answers whether one is there, and the answer is read by
//! its exit code and never by its text: 0 is a domain that is there, 112 is a domain that is not,
//! and anything else, including no exit code at all, is a question launchd did not answer.
//!
//! Everything here is a decision over those answers, kept apart from the commands that ask and
//! start, so that a host with no launchd runs every row of it. A launch goes to a domain that
//! answered, or it is refused. It is never started as an ordinary child of this daemon, because a
//! child keeps the daemon's launch context whatever environment it is given.

use kr_protocol::identity::WorkerProfile;

use super::{
    LaunchOutcome, Readiness, SERVICE_MANAGER_BOUND, ServiceLaunch, WorkerLaunch, WorkerSupervisor,
    command_within,
};

/// What `launchctl print <domain>` says when the domain is not there.
const NO_SUCH_DOMAIN: i32 = 112;

/// What launchd answered about one domain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DomainAnswer {
    /// The domain is there: the command exited with 0.
    Present,
    /// The domain is not there: the command exited with 112.
    Absent,
    /// There is no answer to read: any other exit code, no exit code, a command that did not
    /// answer within its bound, or one that could not be started.
    Unanswered,
}

/// Reads the exit code of `launchctl print <domain>`.
///
/// Only a domain that is `Present` is a place a job can go. `Absent` is an answer too, but an
/// answer that there is nowhere to go, and `Unanswered` is no answer: neither is a reason to start
/// something somewhere else.
#[must_use]
pub(super) const fn domain_answer(exit: Option<i32>) -> DomainAnswer {
    match exit {
        Some(0) => DomainAnswer::Present,
        Some(NO_SUCH_DOMAIN) => DomainAnswer::Absent,
        _ => DomainAnswer::Unanswered,
    }
}

/// One of this user's two launchd domains.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Domain {
    /// `gui/<uid>`: the user's Aqua login, which a job in it goes away with.
    Graphical,
    /// `user/<uid>`: the same user without that login.
    Background,
}

impl Domain {
    /// The domain's name for `launchctl`.
    pub(super) fn target(self, uid: u32) -> String {
        match self {
            Self::Graphical => format!("gui/{uid}"),
            Self::Background => format!("user/{uid}"),
        }
    }
}

/// Where a launch goes: the domain, and the session type its definition says it may be loaded into.
///
/// The type is written into the definition as well as chosen as the domain, so a job that is
/// somehow bootstrapped into the other domain does not load there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Home {
    /// The domain the job is bootstrapped into.
    pub(super) domain: Domain,
    /// The session type the definition names, where it names one.
    pub(super) session_type: Option<&'static str>,
}

impl Home {
    /// A desktop-bound worker's: this user's login, with the desktop's access.
    pub(super) const GRAPHICAL_WORKER: Self = Self {
        domain: Domain::Graphical,
        session_type: Some("Aqua"),
    };
    /// A headless worker's, and a service's where only this domain answered: the same user without
    /// the graphical login.
    pub(super) const BACKGROUND: Self = Self {
        domain: Domain::Background,
        session_type: Some("Background"),
    };
    /// A service's where the graphical domain answered: it belongs to no login session, so its
    /// definition names no type.
    pub(super) const GRAPHICAL_SERVICE: Self = Self {
        domain: Domain::Graphical,
        session_type: None,
    };
}

/// The home a worker of `profile` is started in, whatever launchd answered at start.
///
/// The bootstrap into it is the question: a login that appeared after this daemon started is used
/// at once, and one that has gone is a failed bootstrap and not a start somewhere else.
#[must_use]
pub(super) const fn profile_home(profile: WorkerProfile) -> Home {
    match profile {
        WorkerProfile::DesktopBound => Home::GRAPHICAL_WORKER,
        WorkerProfile::HeadlessUser => Home::BACKGROUND,
    }
}

/// The home a service that is not a worker is started in, from what launchd answered when it was
/// launched, or none when neither domain answered `Present`.
#[must_use]
pub(super) const fn services_home(gui: DomainAnswer, user: DomainAnswer) -> Option<Home> {
    match (gui, user) {
        (DomainAnswer::Present, _) => Some(Home::GRAPHICAL_SERVICE),
        (_, DomainAnswer::Present) => Some(Home::BACKGROUND),
        _ => None,
    }
}

/// The supervisor a Mac daemon chooses when it starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Choice {
    /// launchd, in a domain that answered at each launch.
    Launchd,
    /// Nothing: launchd did not confirm a domain when the daemon started, and the text says what
    /// was found.
    NoDomain(&'static str),
}

/// Chooses between launchd and the refusing supervisor from the two answers of daemon start.
///
/// A domain that is `Present` is enough for launchd: a launch into the other one is its own
/// question, put when it is made. With neither `Present` no domain is confirmed to put a worker
/// in, and nothing else to put it in either.
#[must_use]
pub(super) const fn macos_choice(gui: DomainAnswer, user: DomainAnswer) -> Choice {
    match (gui, user) {
        (DomainAnswer::Present, _) | (_, DomainAnswer::Present) => Choice::Launchd,
        (DomainAnswer::Absent, DomainAnswer::Absent) => Choice::NoDomain(NO_DOMAIN_ABSENT),
        _ => Choice::NoDomain(NO_DOMAIN_UNANSWERED),
    }
}

/// What the refusing supervisor says it is, as the doctor's check and a paired device's answer
/// about a logout read it.
pub const NO_DOMAIN_DESCRIPTION: &str = "nothing: launchd did not confirm a domain for this user \
                                         when this daemon started, so it starts no worker";

/// What was found when launchd answered that neither domain is there.
pub const NO_DOMAIN_ABSENT: &str = "launchd answered that this user has neither a graphical \
                                    domain nor a background domain when this daemon started, so \
                                    no worker and no plugin runtime can be started";

/// What was found when at least one answer was missing and the other was not `Present`.
pub const NO_DOMAIN_UNANSWERED: &str = "launchd did not confirm a graphical or a background \
                                        domain for this user when this daemon started, so no \
                                        worker and no plugin runtime can be started";

/// What a person does about it. The daemon chooses once, when it starts, so a domain that comes
/// back is not seen until it starts again; the command refuses inside a session, and a daemon of
/// one user inside another user's session is no use to this user's own.
pub const NO_DOMAIN_REMEDY: &str = "Run kr host restart from a terminal of this user's own login, \
                                    outside a KalaReach session: this daemon chooses how it \
                                    starts workers once, when it starts.";

/// The supervisor of a daemon for which launchd did not confirm a domain when the daemon started.
///
/// It starts nothing, writes no job definition, and says why when it is asked to start anything
/// and in the doctor's check. It refuses every worker and the plugin runtime, desktop-bound ones
/// too, until the daemon is started again.
#[derive(Clone, Copy, Debug)]
pub struct NoLaunchdDomain {
    found: &'static str,
}

impl NoLaunchdDomain {
    /// Builds the supervisor for the text the daemon's start found: `NO_DOMAIN_ABSENT` or
    /// `NO_DOMAIN_UNANSWERED`.
    #[must_use]
    pub const fn new(found: &'static str) -> Self {
        Self { found }
    }

    /// The refusal a start is given. It starts at "launchd" because the caller adds "could not
    /// start a worker: " in front of it, and it holds the remedy because an outcome has no field
    /// for one.
    fn refusal(&self) -> LaunchOutcome {
        LaunchOutcome::NotStarted {
            detail: format!("{}. {NO_DOMAIN_REMEDY}", self.found),
        }
    }
}

impl WorkerSupervisor for NoLaunchdDomain {
    fn start(&self, _launch: &WorkerLaunch) -> LaunchOutcome {
        self.refusal()
    }

    fn start_service(&self, _launch: &ServiceLaunch) -> LaunchOutcome {
        self.refusal()
    }

    fn describe(&self) -> &'static str {
        NO_DOMAIN_DESCRIPTION
    }

    fn readiness(&self) -> Readiness {
        Readiness::Unavailable {
            found: self.found,
            remedy: NO_DOMAIN_REMEDY,
        }
    }
}

/// Asks `program`, which is `launchctl`, whether `domain` is there.
///
/// Within the service manager's bound; a command that cannot be started, did not answer, or ended
/// without an exit code is `Unanswered`, as it is for any other reason there was no exit code.
pub(super) fn ask(program: &str, domain: &str) -> DomainAnswer {
    match command_within(program, &["print", domain], SERVICE_MANAGER_BOUND) {
        Ok(output) => domain_answer(output.status.code()),
        Err(_) => domain_answer(None),
    }
}

/// Asks about both of this user's domains at once, graphical first.
///
/// At once because each question is given the bound of a service manager's answer and a second one
/// after the first would double the wait of a daemon that starts while `kr new` is waiting for it.
pub(super) fn ask_both(program: &str) -> (DomainAnswer, DomainAnswer) {
    let uid = kr_ipc::paths::current_uid();
    let graphical = Domain::Graphical.target(uid);
    let background = Domain::Background.target(uid);
    std::thread::scope(|scope| {
        let graphical = scope.spawn(|| ask(program, &graphical));
        let background = ask(program, &background);
        (
            graphical.join().unwrap_or(DomainAnswer::Unanswered),
            background,
        )
    })
}

/// Starts a service that is not a worker, in the home that launchd's answers for this launch give.
///
/// `ask` is called once for each launch, so a daemon whose graphical login has gone since an
/// earlier launch is not sent to a domain that is no longer there, and a launch before any login
/// is not refused for good. `start_in` is what puts the job there.
pub(super) fn start_service_with(
    launch: &ServiceLaunch,
    ask: impl FnOnce() -> (DomainAnswer, DomainAnswer),
    start_in: impl FnOnce(Home, &ServiceLaunch) -> LaunchOutcome,
) -> LaunchOutcome {
    let (gui, user) = ask();
    match services_home(gui, user) {
        Some(home) => start_in(home, launch),
        None => LaunchOutcome::NotStarted {
            detail: format!(
                "launchd did not confirm a graphical or a background domain for this user, so {} \
                 was not started",
                launch.label
            ),
        },
    }
}

/// What a failed bootstrap says: where the job was to go, what launchd said, and, for a worker of
/// the desktop-bound profile, what a person does.
///
/// A service has no profile and gets the place and launchd's words only. The sentence starts at
/// "launchd" because the caller adds "could not start a worker: " in front of it.
#[must_use]
pub(super) fn bootstrap_failure(
    said: &str,
    domain: Domain,
    profile: Option<WorkerProfile>,
) -> String {
    match domain {
        Domain::Graphical => {
            let placed =
                format!("launchd did not place it in this user's graphical login ({said})");
            if profile == Some(WorkerProfile::DesktopBound) {
                format!(
                    "{placed}; sign in at the desktop and create the session again, or run kr \
                     host restart from a terminal at the desktop"
                )
            } else {
                placed
            }
        }
        Domain::Background => {
            format!("launchd did not place it in this user's background domain ({said})")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use kr_protocol::ids::{EnvironmentId, SessionId};
    use kr_protocol::scalars::Uuid;
    use kr_protocol::worker::ReservationId;

    const ANSWERS: [DomainAnswer; 3] = [
        DomainAnswer::Present,
        DomainAnswer::Absent,
        DomainAnswer::Unanswered,
    ];

    /// A worker launch whose program is not there and whose directories are `host`'s own, so a
    /// start that reached a spawn or wrote a file would do it inside the host's tree.
    fn launch(host: &kr_ipc::testing::TempHost, profile: WorkerProfile) -> WorkerLaunch {
        WorkerLaunch {
            reservation_id: ReservationId::new(Uuid::from_bytes([1; 16])),
            session_id: SessionId::new(Uuid::from_bytes([2; 16])),
            environment_id: EnvironmentId::new(Uuid::from_bytes([3; 16])),
            display_number: kr_protocol::session::DisplayNumber::new(7),
            program: std::path::PathBuf::from("/nonexistent/kr-worker"),
            rendezvous: host.root().join("rendezvous.sock"),
            runtime_directory: host.root().join("run"),
            state_directory: host.root().join("state"),
            jobs_directory: host.environment().jobs_dir(),
            working_directory: host.root().to_path_buf(),
            desktop_environment: Vec::new(),
            profile,
        }
    }

    /// The nine rows of what a daemon is told at start, graphical answer first.
    fn rows() -> Vec<(DomainAnswer, DomainAnswer)> {
        ANSWERS
            .iter()
            .flat_map(|gui| ANSWERS.iter().map(|user| (*gui, *user)))
            .collect()
    }

    #[test]
    fn launchds_answer_is_read_by_the_exit_code_alone() {
        assert_eq!(domain_answer(Some(0)), DomainAnswer::Present);
        assert_eq!(domain_answer(Some(112)), DomainAnswer::Absent);
        // The status of a job that is not loaded, which is not an answer about a domain.
        assert_eq!(domain_answer(Some(113)), DomainAnswer::Unanswered);
        assert_eq!(domain_answer(Some(1)), DomainAnswer::Unanswered);
        // A command that timed out, was ended, or could not be started has no code to read, and
        // is no evidence that the domain is not there.
        assert_eq!(domain_answer(None), DomainAnswer::Unanswered);
    }

    /// Places a program that stands in for `launchctl`: it records what it was asked and exits with
    /// the code kept in the file named for the domain's kind, `gui` or `user`.
    #[cfg(unix)]
    fn place_asker(folder: &std::path::Path) -> (std::path::PathBuf, std::path::PathBuf) {
        let program = folder.join("domain-asker");
        kr_ipc::testing::place_script(
            &program,
            "#!/bin/sh\nprintf '%s %s\\n' \"$1\" \"$2\" >> \"${0%/*}/asked\"\nread code < \
             \"${0%/*}/${2%%/*}\"\nexit \"$code\"\n",
        );
        (program, folder.join("asked"))
    }

    /// Sets the exit codes the stand-in for `launchctl` answers each kind of domain with.
    #[cfg(unix)]
    fn answer_with(folder: &std::path::Path, gui: i32, user: i32) {
        std::fs::write(folder.join("gui"), gui.to_string()).expect("the code for gui");
        std::fs::write(folder.join("user"), user.to_string()).expect("the code for user");
    }

    /// A Mac daemon is given the supervisor that what `launchctl` says of the two domains chooses:
    /// launchd where one is there, and the refusing one where neither is confirmed.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_mac_daemon_is_given_the_supervisor_its_two_answers_choose() {
        let folder = kr_ipc::testing::PrivateTempDir::create();
        let (program, _) = place_asker(folder.path());
        let program = program.to_str().expect("a path that is text");
        for (gui, user, refuses) in [
            (112, 112, true),
            (113, 1, true),
            (0, 112, false),
            (112, 0, false),
            (0, 0, false),
        ] {
            answer_with(folder.path(), gui, user);
            let supervisor = super::super::macos_supervisor(program);
            assert_eq!(
                supervisor.describe() == NO_DOMAIN_DESCRIPTION,
                refuses,
                "gui {gui}, user {user}: {}",
                supervisor.describe()
            );
            assert_eq!(
                supervisor.readiness() == Readiness::Ready,
                !refuses,
                "gui {gui}, user {user}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn each_domain_is_asked_with_a_read_and_answers_by_its_exit_code() {
        let folder = kr_ipc::testing::PrivateTempDir::create();
        let (program, asked) = place_asker(folder.path());
        let uid = kr_ipc::paths::current_uid();
        for (gui, user, expected) in [
            (0, 112, (DomainAnswer::Present, DomainAnswer::Absent)),
            (112, 0, (DomainAnswer::Absent, DomainAnswer::Present)),
            (113, 1, (DomainAnswer::Unanswered, DomainAnswer::Unanswered)),
        ] {
            answer_with(folder.path(), gui, user);
            let program = program.to_str().expect("a path that is text");
            assert_eq!(ask_both(program), expected, "gui {gui}, user {user}");
            let asked_of = std::fs::read_to_string(&asked).expect("what the stand-in was asked");
            assert!(
                asked_of.contains(&format!("print gui/{uid}\n")),
                "{asked_of}"
            );
            assert!(
                asked_of.contains(&format!("print user/{uid}\n")),
                "{asked_of}"
            );
            std::fs::remove_file(&asked).expect("this case's own record");
        }
    }

    #[test]
    fn a_question_that_cannot_be_put_is_no_answer() {
        let host = kr_ipc::testing::TempHost::create();
        let missing = host.root().join("no-such-launchctl");
        let missing = missing.to_str().expect("a path that is text");
        assert_eq!(ask(missing, "gui/501"), DomainAnswer::Unanswered);
        assert_eq!(
            ask_both(missing),
            (DomainAnswer::Unanswered, DomainAnswer::Unanswered)
        );
    }

    #[test]
    fn a_daemon_chooses_launchd_where_a_domain_answered_and_refuses_where_none_did() {
        let mut launchd = 0;
        let mut refused = 0;
        for (gui, user) in rows() {
            match macos_choice(gui, user) {
                Choice::Launchd => {
                    launchd += 1;
                    assert!(
                        gui == DomainAnswer::Present || user == DomainAnswer::Present,
                        "{gui:?} {user:?}"
                    );
                    // A desktop-bound worker goes to the graphical login with the desktop's access
                    // and a headless one to the background domain, in each of these rows.
                    assert_eq!(
                        profile_home(WorkerProfile::DesktopBound),
                        Home::GRAPHICAL_WORKER
                    );
                    assert_eq!(profile_home(WorkerProfile::HeadlessUser), Home::BACKGROUND);
                }
                Choice::NoDomain(found) => {
                    refused += 1;
                    assert!(
                        gui != DomainAnswer::Present && user != DomainAnswer::Present,
                        "{gui:?} {user:?}"
                    );
                    // Both profiles and the plugin runtime are refused, and nothing is written or
                    // started: the program is not there, so a spawn would fail inside the host.
                    let host = kr_ipc::testing::TempHost::create();
                    let supervisor = NoLaunchdDomain::new(found);
                    for profile in [WorkerProfile::DesktopBound, WorkerProfile::HeadlessUser] {
                        let launch = launch(&host, profile);
                        let refusals = [
                            supervisor.start(&launch),
                            supervisor.start_service(&launch.service()),
                        ];
                        for outcome in refusals {
                            let LaunchOutcome::NotStarted { detail } = outcome else {
                                panic!("{gui:?} {user:?} {profile:?}: refused, not {outcome:?}");
                            };
                            assert!(detail.starts_with("launchd "), "{detail}");
                            assert!(detail.contains("kr host restart"), "{detail}");
                        }
                        assert!(
                            std::fs::read_dir(host.environment().jobs_dir())
                                .map_or(true, |mut entries| entries.next().is_none()),
                            "{gui:?} {user:?} {profile:?}: nothing was written or started"
                        );
                    }
                }
            }
        }
        assert_eq!(
            (launchd, refused),
            (5, 4),
            "five rows use launchd, four refuse"
        );
    }

    #[test]
    fn the_refusing_supervisor_fails_the_doctors_check_and_says_which_row_it_read() {
        let absent = macos_choice(DomainAnswer::Absent, DomainAnswer::Absent);
        let Choice::NoDomain(found) = absent else {
            panic!("neither domain there refuses");
        };
        assert_eq!(found, NO_DOMAIN_ABSENT);
        assert!(found.contains("answered"), "{found}");
        assert!(found.contains("neither"), "{found}");
        for (gui, user) in rows() {
            let Choice::NoDomain(found) = macos_choice(gui, user) else {
                continue;
            };
            assert!(found.ends_with("can be started"), "{found}");
            assert!(found.contains("when this daemon started"), "{found}");
            if (gui, user) != (DomainAnswer::Absent, DomainAnswer::Absent) {
                // An unanswered question is not an answer that nothing is there.
                assert_eq!(found, NO_DOMAIN_UNANSWERED, "{gui:?} {user:?}");
                assert!(found.contains("did not confirm"), "{found}");
                assert!(!found.contains("answered"), "{found}");
            }
            let supervisor = NoLaunchdDomain::new(found);
            assert_eq!(
                supervisor.readiness(),
                Readiness::Unavailable {
                    found,
                    remedy: NO_DOMAIN_REMEDY
                }
            );
            assert_eq!(supervisor.describe(), NO_DOMAIN_DESCRIPTION);
        }
        // What the daemon says it is does not say that launchd confirmed that nothing is there.
        assert!(NO_DOMAIN_DESCRIPTION.starts_with("nothing: "));
        assert!(NO_DOMAIN_DESCRIPTION.contains("did not confirm a domain"));
        assert!(NO_DOMAIN_DESCRIPTION.contains("when this daemon started"));
        assert!(!NO_DOMAIN_DESCRIPTION.contains("confirmed no domain"));
        // The remedy names the command, where it is run from, and why a daemon needs it.
        assert!(NO_DOMAIN_REMEDY.contains("kr host restart"));
        assert!(NO_DOMAIN_REMEDY.contains("this user's own login"));
        assert!(NO_DOMAIN_REMEDY.contains("outside a KalaReach session"));
        assert!(NO_DOMAIN_REMEDY.contains("once, when it starts"));
    }

    #[test]
    fn a_service_goes_to_the_domain_that_answered_and_a_worker_to_its_profiles() {
        for (gui, user) in rows() {
            let expected = if gui == DomainAnswer::Present {
                Some(Home::GRAPHICAL_SERVICE)
            } else if user == DomainAnswer::Present {
                Some(Home::BACKGROUND)
            } else {
                None
            };
            assert_eq!(services_home(gui, user), expected, "{gui:?} {user:?}");
        }
        // A service in the graphical domain names no session type; one in the background domain
        // names Background, which launchd refuses to load a job without in that domain.
        assert_eq!(Home::GRAPHICAL_SERVICE.session_type, None);
        assert_eq!(Home::BACKGROUND.session_type, Some("Background"));
        assert_eq!(Home::GRAPHICAL_WORKER.session_type, Some("Aqua"));
        assert_eq!(Home::GRAPHICAL_SERVICE.domain.target(501), "gui/501");
        assert_eq!(Home::GRAPHICAL_WORKER.domain.target(501), "gui/501");
        assert_eq!(Home::BACKGROUND.domain.target(501), "user/501");
    }

    #[test]
    fn a_service_is_put_where_each_launch_finds_a_domain_and_not_where_an_earlier_one_did() {
        let host = kr_ipc::testing::TempHost::create();
        let service = launch(&host, WorkerProfile::HeadlessUser).service();
        let mut homes = Vec::new();
        for answers in [
            (DomainAnswer::Present, DomainAnswer::Absent),
            (DomainAnswer::Absent, DomainAnswer::Present),
            (DomainAnswer::Unanswered, DomainAnswer::Absent),
        ] {
            let outcome = start_service_with(
                &service,
                || answers,
                |home, _launch| {
                    homes.push(home);
                    LaunchOutcome::NotStarted {
                        detail: "recorded".to_owned(),
                    }
                },
            );
            let LaunchOutcome::NotStarted { detail } = outcome else {
                panic!("nothing starts here: {outcome:?}");
            };
            if answers.0 == DomainAnswer::Unanswered {
                assert!(detail.starts_with("launchd did not confirm"), "{detail}");
                assert!(detail.contains(&service.label), "{detail}");
            }
        }
        assert_eq!(
            homes,
            [Home::GRAPHICAL_SERVICE, Home::BACKGROUND],
            "launchd did not confirm a domain for the third launch, which started nothing"
        );
    }

    #[test]
    fn a_failed_bootstrap_says_where_the_job_was_to_go_and_what_launchd_said() {
        let said = "launchctl bootstrap: Input/output error";
        let desktop_bound =
            bootstrap_failure(said, Domain::Graphical, Some(WorkerProfile::DesktopBound));
        assert!(
            desktop_bound.starts_with("launchd did not place it"),
            "{desktop_bound}"
        );
        assert!(desktop_bound.contains(said), "{desktop_bound}");
        assert!(desktop_bound.contains("graphical login"), "{desktop_bound}");
        assert!(
            desktop_bound.contains("sign in at the desktop"),
            "{desktop_bound}"
        );
        assert!(
            desktop_bound.contains("kr host restart from a terminal at the desktop"),
            "{desktop_bound}"
        );

        let headless =
            bootstrap_failure(said, Domain::Background, Some(WorkerProfile::HeadlessUser));
        assert!(headless.contains(said), "{headless}");
        assert!(headless.contains("background domain"), "{headless}");
        assert!(!headless.contains("graphical"), "{headless}");
        assert!(!headless.contains("sign in"), "{headless}");

        // A service has no profile: it gets the place and launchd's words, and no advice that is
        // about a session.
        for domain in [Domain::Graphical, Domain::Background] {
            let service = bootstrap_failure(said, domain, None);
            assert!(service.contains(said), "{service}");
            assert!(!service.contains("sign in"), "{service}");
            assert!(!service.contains("kr host restart"), "{service}");
        }
        assert!(bootstrap_failure(said, Domain::Graphical, None).contains("graphical login"));
        assert!(bootstrap_failure(said, Domain::Background, None).contains("background domain"));
    }
}
