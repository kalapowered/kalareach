//! Starting the daemon: the lock, the generation, the clocks and what a start sweeps.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use kr_ipc::paths::EnvironmentPaths;
use kr_ipc::verify::ControllerIdentity;
use kr_protocol::hostinfo::export::Sentence;
use kr_protocol::identity::BootIdentity;
use kr_protocol::ids::{BootEpoch, BuildId, CapabilityRevision, EnvironmentId, SessionId};
use kr_protocol::session::ClosureReason;
use kr_transport::window::ActionWindowIssuer;
use tokio::sync::Mutex;

use crate::desktop::power::Inhibitor;
use crate::directory::Directory;
use crate::error::{ControllerError, Result};
use crate::quiet::{RealTimer, Timer};
use crate::registry::{LaunchPhase, Registry};
use crate::singleton::SingletonLock;
use crate::supervision::{JobRetirement, WorkerSupervisor};

use super::barrier::{DEBT_PASS_INTERVAL, Debts, PassSchedule, Published, Reach};
use super::capabilities::{DesktopReading, capability_revision, resolved_desktop};
use super::close::Death;
use super::inhibition::DemandScan;
use super::{Clocks, Controller, net};

#[cfg(test)]
use super::BlockingPause;
#[cfg(feature = "testing")]
use super::DeregistrationHold;
#[cfg(any(feature = "testing", test))]
use super::ReadPause;
#[cfg(feature = "testing")]
use super::ThreadPause;

/// How long a daemon's start spends looking at the worker jobs its environment still has defined.
///
/// Each job takes launchd a few milliseconds to answer for, so this is room for hundreds of them. A
/// launchd that has stopped answering costs a start this long, and the bounded questions about the
/// job in hand when it runs out, rather than the start; the jobs not reached are looked at again by
/// the next one.
pub const JOB_SWEEP_BOUND: std::time::Duration = std::time::Duration::from_secs(30);

/// How often privacy mode's record retries what it owes and tells each worker it owes a notice.
pub const PRIVACY_TICK: std::time::Duration = std::time::Duration::from_secs(1);

/// How often the watch over paired devices looks for one that is no longer paired.
pub const DEVICE_WATCH_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5 * 60);

/// How long one worker is given to take a privacy generation and answer.
///
/// A generation that turns privacy mode on waits, in the worker, for the attention store to stop
/// releasing the session's text and for the text leases already out to end: two seconds and one
/// lease at most. The rest is the session's own cleanup.
const PRIVACY_EXCHANGE: std::time::Duration = std::time::Duration::from_secs(15);

/// The file this environment's current boot identity is recorded in.
///
/// It lives in the state directory rather than the runtime one because it has to outlive the boot
/// it names, and a runtime directory does not.
pub const BOOT_FILE: &str = "boot";

/// The longest boot record this host reads.
const BOOT_FILE_LIMIT: u64 = 1_024;

/// How the description process is started: the program found beside the daemon, run in the state
/// directory with the runtime directory the daemon keeps. The daemon always asks the operating
/// system to hold the process to its memory ceiling where the platform has such a limit, beside its
/// own reading of the process.
fn description_launch(
    program: PathBuf,
    environment: Vec<(std::ffi::OsString, std::ffi::OsString)>,
    runtime_dir: &std::path::Path,
    state_dir: &std::path::Path,
) -> kr_describe::supervise::Launch {
    kr_describe::supervise::Launch {
        program,
        arguments: vec!["--runtime-dir".into(), runtime_dir.as_os_str().to_owned()],
        working_directory: state_dir.to_path_buf(),
        environment,
        models: crate::describe::host::models_dir(state_dir),
        system_memory_limit: true,
    }
}

impl Controller {
    /// Starts the description host and the reading of every session's facts, once, at the daemon's
    /// start: the host takes the owner's settings from the configuration document, finds the
    /// description process beside the daemon, and tracks every session the directory holds.
    ///
    /// A host that cannot start leaves the daemon serving pins and deterministic titles, as one
    /// without descriptions does: descriptions are never what stops a daemon. A registry that
    /// cannot be read stops the start here as it does at every other step.
    ///
    /// # Errors
    ///
    /// Returns an error when the registry cannot be read.
    pub(crate) async fn start_descriptions(self: &std::sync::Arc<Self>) -> Result<()> {
        let settings = self.description_settings();
        self.descriptions.note_start_settings(&settings);
        let setup = self.description_host_setup(settings);
        let started =
            tokio::task::spawn_blocking(move || crate::describe::host::DescribeHost::start(setup))
                .await;
        let host = match started {
            Ok(Ok(host)) => host,
            Ok(Err(error)) => {
                eprintln!("kr-controller: descriptions are not generated on this host: {error}");
                return Ok(());
            }
            Err(_) => return Ok(()),
        };
        if self.descriptions.set_host(host).is_err() {
            return Ok(());
        }
        self.describe_open_workers().await
    }

    /// How the description host is built from the daemon's own paths: the description process the
    /// installation ships, started with this environment's runtime and state directories, and the
    /// owner's settings.
    fn description_host_setup(
        &self,
        settings: kr_describe::resource::ResourceSettings,
    ) -> crate::describe::host::Setup {
        let state_dir = self.paths.state_dir().to_path_buf();
        let placed = self.description_placement(&state_dir);
        crate::describe::host::Setup {
            environment_id: self.paths.environment_id(),
            launch: description_launch(
                placed.program,
                placed.environment,
                self.paths.runtime_dir(),
                &state_dir,
            ),
            state_dir,
            build: self.build_id.as_str().to_owned(),
            catalogue: placed.catalogue,
            target: placed.target,
            processor: placed.processor,
            settings,
            clock: placed.clock,
            privacy: self.privacy.state(),
            conditions: placed.conditions,
            abandon: placed.abandon,
            free_space: placed.free_space,
            stall: placed.stall,
        }
    }

    /// Starts tracking every session the directory holds, and reading its facts.
    ///
    /// # Errors
    ///
    /// Returns an error when the registry cannot be read.
    pub(crate) async fn describe_open_workers(&self) -> Result<()> {
        // In one section under the registry's lock, as a worker is made known (`publish_worker`):
        // a closure recorded after this section has the worker's tidying still to run, and the
        // tidying stops what this starts, and one recorded before it is found here and nothing is
        // started for its session.
        let registry = self.registry.lock().await;
        let directory = self.directory_workers().await;
        let workers = Self::without_a_closure(&registry, directory)?;
        #[cfg(test)]
        self.after_a_start_reads_the_directory.wait().await;
        for worker in workers {
            self.describe_worker(&worker);
        }
        drop(registry);
        Ok(())
    }

    /// Starts tracking one session the directory holds, and reading its facts.
    pub(crate) fn describe_worker(&self, worker: &crate::directory::KnownWorker) {
        let Some(host) = self.descriptions.host().cloned() else {
            return;
        };
        let descriptor = &worker.descriptor;
        host.session_opened(
            descriptor.session_id,
            descriptor.session_epoch,
            kr_describe::context::ContextBinding::new(format!(
                "display-{}/epoch-{}",
                descriptor.display_number.get(),
                descriptor.session_epoch.get()
            )),
        );
        self.descriptions
            .watch_links(self.me.clone(), &host, worker.clone());
    }

    /// Tells the description host a session closed, and stops reading its facts.
    pub(crate) fn describe_session_closed(&self, session_id: SessionId) {
        self.descriptions.stop_links(session_id);
        if let Some(host) = self.descriptions.host() {
            host.session_closed(session_id);
        }
    }

    /// The owner's settings for descriptions, as the configuration document now says them: each
    /// is on, or off for battery, unless the document chooses otherwise.
    ///
    /// A document this host cannot use turns them off: on is the product default and wider than
    /// anything the owner could have chosen, and the owner's choice is in that document. The
    /// effective-value report reads the same resolver, so it says what the daemon does.
    pub(crate) fn description_settings(&self) -> kr_describe::resource::ResourceSettings {
        self.description_settings_of(&self.configuration())
    }

    /// [`Self::description_settings`] from one reading of the configuration, which is the reading
    /// an acceptance took and its report describes: the settings the host takes and the numbers a
    /// person is shown cannot come from two readings of a file that may have moved between them.
    ///
    /// The budgets are those the reading decides, and where it decides nothing, those this host
    /// last accepted.
    pub(crate) fn description_settings_of(
        &self,
        resolver: &kr_worker::config::Resolver,
    ) -> kr_describe::resource::ResourceSettings {
        let settings = resolver.description_settings();
        let chosen = crate::config::description_budgets_in_force(resolver).unwrap_or_else(|| {
            *self
                .description_budgets
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        });
        // What the owner chose, as the intersection has it: a ceiling the host cannot honour is
        // not passed on, and a reserve below the floor is passed as written because the policy
        // keeps the larger of it and the floor it reads from this machine.
        let budgets =
            crate::config::ceilings::intersect_description_budgets(chosen, self.hard_limits());
        kr_describe::resource::ResourceSettings {
            enabled: settings.enabled,
            on_battery: settings.on_battery,
            owner_ceiling_bytes: budgets
                .process_memory
                .configured
                .filter(|_| !budgets.process_memory.refused),
            owner_reserve_bytes: budgets.reserve.configured,
        }
    }

    /// Raises the memory reserve the description host keeps free to `reserve`, or with `None`
    /// lifts the raise, so that the host reads the reserve the configuration document sets again.
    ///
    /// This is the route for this crate's own tests, and no evidence that a person can configure
    /// the reserve or download the model by it. The rest of the settings are the ones the document
    /// and the person's own calls put in force: descriptions on or off, inference on battery and
    /// the owner's ceiling. Every acceptance of the configuration document applies the document's
    /// settings again, so a raise lasts only until the next one.
    #[cfg(feature = "testing")]
    pub fn set_description_reserve(&self, reserve: Option<u64>) {
        let mut settings = self.description_settings();
        if let Some(value) = reserve {
            settings.owner_reserve_bytes = Some(value);
        }
        self.descriptions.apply_settings(settings);
    }

    /// Waits until the restore list's file holds every change made so far, for a suite that reads
    /// the file while the daemon runs. Nothing in the daemon waits for the file.
    #[cfg(feature = "testing")]
    pub async fn restore_settled(&self) {
        self.restore.settled().await;
    }

    /// Where the description process is, what it is told, which profiles it may choose from, and
    /// the clock and conditions the host reads: the shipped ones, unless a test placed others.
    fn description_placement(&self, state_dir: &std::path::Path) -> crate::describe::Placement {
        #[cfg(feature = "testing")]
        if let Some(hooked) = crate::describe::hooks::placement_for(state_dir) {
            return hooked;
        }
        let _ = state_dir;
        crate::describe::Placement {
            program: self.worker_program.parent().map_or_else(
                || std::path::PathBuf::from("kr-describe-inference"),
                |directory| directory.join("kr-describe-inference"),
            ),
            environment: Vec::new(),
            catalogue: kr_describe::profile::catalogue::Catalogue::builtin()
                .unwrap_or_else(|_| unreachable!("this build ships profiles it can run")),
            target: kr_describe::environment::build_target().to_owned(),
            processor: kr_describe::processor::Features::running(),
            clock: crate::describe::host::Clock::default(),
            conditions: None,
            abandon: false,
            free_space: None,
            stall: None,
        }
    }

    /// Starts the daemon: takes the lock, advances the generation and rebuilds the directory.
    ///
    /// # Errors
    ///
    /// Returns an error when another daemon owns the environment, the registry cannot be opened,
    /// or the controller identity is missing.
    pub async fn start(setup: ControllerSetup) -> Result<Arc<Self>> {
        Self::start_with(
            setup,
            Clocks::system(),
            Arc::new(RealTimer),
            None,
            None,
            None,
        )
        .await
    }

    /// Starts the daemon on the clocks a test gives it, by the same path [`Self::start`] takes on
    /// the machine's own.
    ///
    /// # Errors
    ///
    /// As [`Self::start`].
    #[cfg(feature = "testing")]
    pub async fn start_on_clocks(setup: ControllerSetup, clocks: Clocks) -> Result<Arc<Self>> {
        Self::start_with(setup, clocks, Arc::new(RealTimer), None, None, None).await
    }

    /// Starts the daemon with the wait between the passes of its backup carrier in the hands of
    /// `timer`, which a test releases when it has seen how long the daemon asked to wait.
    ///
    /// # Errors
    ///
    /// As [`Self::start`].
    #[cfg(feature = "testing")]
    pub async fn start_on_timer(
        setup: ControllerSetup,
        timer: Arc<dyn Timer>,
    ) -> Result<Arc<Self>> {
        Self::start_with(setup, Clocks::system(), timer, None, None, None).await
    }

    /// Starts the daemon on the clocks a test gives it, with the waits of its carriers in the hands
    /// of `timer`.
    ///
    /// # Errors
    ///
    /// As [`Self::start`].
    #[cfg(feature = "testing")]
    pub async fn start_on_clocks_and_timer(
        setup: ControllerSetup,
        clocks: Clocks,
        timer: Arc<dyn Timer>,
    ) -> Result<Arc<Self>> {
        Self::start_with(setup, clocks, timer, None, None, None).await
    }

    /// As [`Self::start_on_clocks_and_timer`], with the waits of the reader of the host's own
    /// mailbox in the hands of `mailbox_timer`, the waits of the reader of the signed release
    /// matrix in the hands of `release_matrix_timer`, and the waits of the keeper that lists this
    /// computer in the account in the hands of `machine_listing_timer`, and not of `timer`.
    ///
    /// A suite that holds the carriers' waits and reads the order they were asked for in has no
    /// use for the waits of a task it is not about, and gives that task a timer of its own, which
    /// it never releases.
    ///
    /// # Errors
    ///
    /// As [`Self::start`].
    #[cfg(feature = "testing")]
    pub async fn start_on_clocks_and_timers(
        setup: ControllerSetup,
        clocks: Clocks,
        timer: Arc<dyn Timer>,
        mailbox_timer: Arc<dyn Timer>,
        release_matrix_timer: Arc<dyn Timer>,
        machine_listing_timer: Arc<dyn Timer>,
    ) -> Result<Arc<Self>> {
        Self::start_with(
            setup,
            clocks,
            timer,
            Some(mailbox_timer),
            Some(release_matrix_timer),
            Some(machine_listing_timer),
        )
        .await
    }

    async fn start_with(
        setup: ControllerSetup,
        clocks: Clocks,
        timer: Arc<dyn Timer>,
        mailbox_timer: Option<Arc<dyn Timer>>,
        release_matrix_timer: Option<Arc<dyn Timer>>,
        machine_listing_timer: Option<Arc<dyn Timer>>,
    ) -> Result<Arc<Self>> {
        // The start is a long chain of steps, and its state is large. It is kept on the heap, so
        // that a caller that polls it from a small stack, as a test's thread is, does not hold it.
        Box::pin(Self::start_passing(
            setup,
            clocks,
            PassSchedule::every(DEBT_PASS_INTERVAL),
            timer,
            mailbox_timer,
            release_matrix_timer,
            machine_listing_timer,
        ))
        .await
    }

    /// The one start, with the schedule its debt pass keeps, the timer its carriers wait by and
    /// the timers the reader of the host's own mailbox, the reader of the signed release matrix and
    /// the keeper that lists this computer in the account wait by, when they are others.
    pub(super) async fn start_passing(
        setup: ControllerSetup,
        clocks: Clocks,
        passes: PassSchedule,
        timer: Arc<dyn Timer>,
        mailbox_timer: Option<Arc<dyn Timer>>,
        release_matrix_timer: Option<Arc<dyn Timer>>,
        machine_listing_timer: Option<Arc<dyn Timer>>,
    ) -> Result<Arc<Self>> {
        let Clocks {
            continuous: clock,
            wall,
        } = clocks;
        setup.paths.create()?;
        // The lock comes before everything the environment owns: the registry's own creation and
        // migration, the persistent identity, the generation and the directory. Two daemons
        // starting together would otherwise both run the schema creation, and both find an empty
        // key store, and the loser would overwrite the key every live worker recorded at spawn.
        let mut lock = SingletonLock::acquire(&setup.paths.singleton_lock(), setup.environment_id)?;
        let mut registry = Registry::open(setup.paths.registry_database(), setup.environment_id)?;
        // The copy of the document this environment last accepted decides the restrictions in force
        // from the first request, so it is read before the generation moves and before anything is
        // accepted: a copy this build cannot read would lift the rights ceiling, the enrolment
        // budgets and the disable policy the owner accepted, and the daemon does not start over it.
        let durably_accepted = registry.accepted_configuration()?;
        let accepted_document = crate::config::from_record(durably_accepted.document.as_deref())
            .map_err(|state| ControllerError::RegistryUnavailable {
                detail: format!(
                    "the registry of environment {} holds the configuration document it accepted \
                     in a form this build cannot read ({}), and a daemon that started without it \
                     would lift the restrictions it records: use a release that reads it",
                    setup.environment_id,
                    state.as_str(),
                ),
            })?;
        // The limits it accepted, held as five numbers. A copy holds the number in force for a limit
        // its document had refused, so the numbers come out as this host last accepted them; a
        // limit the copy lacks is the compiled maximum, and one it holds outside its range, which
        // no copy this build wrote does, is read as the compiled maximum too.
        let accepted_limits = accepted_document.as_ref().map_or_else(
            crate::config::AcceptedLimits::default,
            |document| {
                crate::config::AcceptedLimits::decided(
                    &crate::config::ceilings::limits(
                        &document.ceilings,
                        crate::config::ceilings::HOST_WIDE_COUNT_BUILT,
                    ),
                    crate::config::AcceptedLimits::default(),
                )
            },
        );
        // Before the generation moves and before anything is recovered, adopted or accepted: on
        // Windows an environment's work stays in one login session, so a daemon that is not in the
        // session its earlier work still runs in does not take that work over.
        #[cfg(windows)]
        {
            let here = kr_ipc::starter::current_session().map_err(|error| {
                ControllerError::supervision(format!("this daemon's login session: {error}"))
            })?;
            crate::supervision::windows::refuse_work_in_another_session(&registry, here)?;
        }
        let generation = lock.advance(&mut registry)?;
        // The environment's machine group: minted here at its first start, and read from then on.
        // A record that cannot be used does not stop the daemon: it serves with no group, takes
        // no step, and says so in its diagnostics.
        let machine =
            super::machine_group::Machine::open(&lock, &setup.paths, kr_ipc::now_ms().get())?;
        // The configured session number, intersected with what this machine's resources allow,
        // becomes the number admission enforces. Only when the document actually names one: a
        // document that says nothing, and one this build cannot read, must not lift a restriction
        // the owner accepted through some other path.
        let startup_configuration = crate::config::open(&setup.paths);
        // A document on disk is not evidence that this host ever acted on it. An edit is written
        // before its effects run, so a daemon that stopped in between leaves a file nothing has
        // been done about, and a file edited while no daemon was running is the same case. The
        // durable record is the only thing that says which document this environment accepted:
        // anything else is an edit this host has not seen yet, and it goes through acceptance
        // below rather than being taken for a fact.
        let unaccepted = crate::config::unaccepted(
            accepted_document.as_ref(),
            startup_configuration.loaded().document.as_ref(),
            accepted_limits,
        );
        // The document whose effects are in force, which is the one the record holds and not the
        // one on disk. What an edit owes is the difference between the two, so a daemon that seeded
        // itself from the file would derive nothing from a ceiling somebody removed while it was
        // not running, and would fence nothing.
        // The rights ceiling this environment accepted is in force from the first request, before
        // any acceptance below runs: it is what the fences recorded against it were raised for.
        let rights_ceiling =
            Arc::new(std::sync::Mutex::new(accepted_document.as_ref().and_then(
                |document| crate::config::ceilings::configured_rights(&document.ceilings),
            )));
        // So are the enrolment budgets it accepted. A startup reading that loaded a document
        // replaces them below, by the session number's rule; one that decided nothing leaves them.
        let accepted_budgets = accepted_document
            .as_ref()
            .map(|document| crate::config::catalogue::budgets(&document.ceilings));
        // And the disable policy it accepted, which a startup reading that decides nothing leaves
        // in force over a catalogue record that is new or older than the document.
        let accepted_policy = accepted_document
            .as_ref()
            .map(|document| crate::config::ceilings::disable_policy(&document.ceilings).value);
        // And the description budgets it accepted, which a startup reading that decides nothing
        // leaves in force.
        let accepted_description_budgets = accepted_document
            .as_ref()
            .and_then(|document| document.ceilings.description_budgets);
        // The gateways a credential may name, from the document this environment accepted. That is
        // the list the registry's record states, which a release that does not read the section
        // drops: so it only decides what may be used until the document on disk is read, and never
        // what is let go of ([`Controller::apply_push_gateways`]).
        let gateways = Arc::new(crate::push::gateways::AllowedGateways::new(
            &crate::push::gateway_origin_for_start(),
            accepted_document
                .as_ref()
                .map_or(&[][..], |document| document.push.gateways()),
        ));
        let mut accepted_configuration = crate::config::AcceptedState {
            revision: durably_accepted.revision,
            document: accepted_document,
            sessions: registry.session_limit()?,
        };
        if let Some(limit) = crate::config::session_limit_in_force(
            &startup_configuration,
            crate::config::HardLimits::default(),
        ) {
            registry.set_session_limit(limit)?;
            accepted_configuration.sessions = limit;
        }
        let sessions_in_force = accepted_configuration.sessions;
        let in_force = crate::config::InForce::of(&startup_configuration);
        let startup_budgets = crate::config::catalogue::budgets_in_force(&startup_configuration);
        let startup_policy =
            crate::config::catalogue::disable_policy_in_force(&startup_configuration);
        let description_budgets =
            crate::config::description_budgets_in_force(&startup_configuration)
                .or(accepted_description_budgets)
                .unwrap_or_default();
        // The sequence of the limits starts at 1 at each start: a later daemon has a higher
        // generation, so a restarted sequence never orders below an older daemon's.
        let started_with = crate::config::limits_in_force(&startup_configuration, accepted_limits)
            .unwrap_or(accepted_limits);
        let held_limits = crate::config::HeldLimits {
            sequence: 1,
            accepted: started_with,
            narrowed: crate::config::LimitsNarrowed::of(started_with),
        };
        // The network and the voice broker come from this same reading, and from nothing a
        // process inherited: section 26 keeps a provider origin out of reach of an environment
        // variable. They apply for as long as this daemon runs.
        //
        // The platform's own proxy settings are read here too, and only when the document asks to
        // follow them (the key is true and `network.proxy_url` names none): a document that is
        // not followed makes no read at all.
        let platform_settings = net::platform_proxy::settings_of_the_start();
        let follows_the_platform = startup_configuration
            .loaded()
            .document
            .as_ref()
            .is_some_and(|document| net::platform_proxy::follows(&document.network));
        let reading = if follows_the_platform {
            Self::read_the_platform(Arc::clone(&platform_settings)).await
        } else {
            net::platform_proxy::Reading::NotRead
        };
        let mut started = crate::config::Started::of(startup_configuration.loaded(), &reading);
        drop(startup_configuration);
        let identity = (setup.identity)()?;
        let boot_epoch = kr_ipc::identity::boot_epoch(&setup.boot_identity)?;
        // The machine's own continuous clock. The leases of the session text the attention module
        // releases are held to it, and so is the offline bound's time, which is taken as the policy
        // holding it is restored and before anything remote is decided under it: from what this
        // boot recorded of it, advanced by this clock, and never less than this host's reading of
        // UTC says. It is made before the registry records the start, which reads it.
        let shared_clock: Arc<dyn kr_ipc::clock::SharedClock> =
            Arc::new(kr_ipc::clock::SystemSharedClock);
        let boot_clock = crate::boots::BootClock::new(Arc::clone(&shared_clock), boot_epoch);
        let boot = setup.boot_identity.clone();
        let paths = setup.paths.clone();
        let recorded_revision = capability_revision(&paths);
        let started_at_ms = kr_ipc::now_ms();
        let authority_revision = registry.authority_revision()?;
        // The sessions whose worker is recorded now, which no launch of this run is among.
        let earlier_sessions = super::configuration::sessions_with_a_worker(&registry, |_| false)?;
        // The workers an earlier run recorded, with the revision each last acknowledged. What they
        // still hold of the revisions they acknowledged is read back once the start is done
        // ([`Controller::recover_what_workers_hold`]).
        let recorded_workers: Vec<(
            kr_protocol::ids::SessionId,
            kr_protocol::ids::AuthorityRevision,
        )> = registry
            .workers()?
            .into_iter()
            .map(|worker| (worker.session_id, worker.acknowledged_revision))
            .collect();
        // This run remembers nothing of what that run announced to them. A worker may have fenced
        // a revision by itself only when the registry shows that revision still owed to it: one the
        // earlier run saw every worker acknowledge left nothing unread, and a worker made after the
        // revisions that passed was told none of them. So the barrier is told only of the workers
        // behind a fence that is owed ([`crate::authority::AuthorityBarrier::recovered`]).
        let owed = registry.fence_owed()?;
        let behind_an_owed_fence: Vec<kr_protocol::ids::SessionId> = recorded_workers
            .iter()
            .filter(|(_, held)| owed.is_some_and(|owed| *held < owed))
            .map(|(session_id, _)| *session_id)
            .collect();
        let project = Arc::new(crate::project::ProjectModule::open(&setup.paths).await?);
        // Whether this host runs Git for a paired device is proved once here, before anything is
        // served, and again at each `host.doctor`.
        let qualification = project.qualify().await;
        // A platform that confines nothing is not news; a Linux or macOS host that could not prove
        // it is.
        if matches!(
            qualification.refusal(),
            Some(
                kr_project::service::Refusal::SupportSet | kr_project::service::Refusal::Invocation
            )
        ) {
            eprintln!(
                "kr-controller: no repository operation is served to a paired device: {}",
                qualification.detail()
            );
        }
        // The change-set service reads every repository through the project service's own opened
        // handles and restricted execution profile, so it takes that service rather than opening
        // a second one.
        let changesets = Arc::new(
            crate::changeset::ChangeSetModule::open(&setup.paths, Arc::clone(project.service()))
                .await?,
        );
        // Opening the backup store migrates it and touches the disk, so it runs on a blocking
        // task rather than on the daemon's reactor, exactly as the two above do.
        let backup = {
            let paths = setup.paths.clone();
            Arc::new(
                tokio::task::spawn_blocking(move || {
                    crate::backup::BackupService::open(paths.state_dir())
                })
                .await
                .map_err(|_| ControllerError::RegistryUnavailable {
                    detail: "the backup service could not be opened".to_owned(),
                })??,
            )
        };
        // The executable the daemon was told to start, resolved here rather than at the launch: a
        // worker runs in a directory of its own, so a relative name would be looked for beneath
        // that instead of beneath the directory this daemon was started in. It is resolved before
        // the daemon is built, because what builds it cannot fail.
        let worker_program = kr_ipc::paths::resolve_here(setup.worker_program)?;
        // The plugin runtime is found beside the worker, as the description process is, and reads
        // its components from the catalogue's own store. Nothing here starts it: it is started
        // when a worker first asks.
        let supervisor: Arc<dyn WorkerSupervisor> = Arc::from(setup.supervisor);
        let plugin_runtime = Arc::new(super::plugin_runtime::PluginRuntime::new(
            setup.paths.clone(),
            Arc::clone(&supervisor),
            worker_program.parent().map_or_else(
                || PathBuf::from(format!("kr-plugin-host{}", std::env::consts::EXE_SUFFIX)),
                |directory| {
                    directory.join(format!("kr-plugin-host{}", std::env::consts::EXE_SUFFIX))
                },
            ),
            setup
                .paths
                .state_dir()
                .join("catalogue")
                .join(kr_plugin_catalogue::PACKAGES_ROOT),
        ));
        // The grants and the invitations live in the daemon's own registry database, beside the
        // devices that hold them, so an authority object and the device it was issued to are in
        // one file and one backup.
        // This host's own device identity is derived from its environment, the same way the
        // network half derives it, so the feed speaks for the same host across restarts.
        let host_device_id = kr_protocol::ids::DeviceId::new(setup.environment_id.get());
        let sharing = Arc::new(crate::sharing::SharingService::new(
            crate::grants::GrantDirectory::open(setup.paths.registry_database())?,
            host_device_id,
            boot_clock.clone(),
        ));
        // The policy and the feed are read back from the store rather than rebuilt empty. A host
        // that came back unrestricted after every restart would be the same failure as one that
        // accepted a restored old policy, by a different route.
        let held = sharing.grants().stored_policy()?;
        let policy_held = held.is_some();
        let stored = match held {
            Some(stored) => stored,
            None => crate::grants::HostPolicy::personal(authority_revision).snapshot(),
        };
        // The start is recorded before anything else of this boot is: before the clock floor, before
        // any worker is adopted and before a device's access is given a start point, so no start
        // point is ever one of a boot that the record does not hold. A start that cannot be
        // recorded does not go on.
        let started_in = registry.record_boot(&boot_clock)?;
        started_in.report();
        // The transfer service reads the host's counter of this boot, and only where the record
        // of boots has just told the boot apart from every other, so it opens after the start is
        // recorded.
        let transfer = Arc::new(
            crate::transfer::TransferModule::open(
                &setup.paths,
                wall.clone(),
                boot_clock.clone(),
                started_in.state,
            )
            .await?,
        );
        // The host's one reading of UTC in this boot, which every worker maps too. It is opened,
        // adopted or created here, before any worker is adopted or spawned, and it starts at least
        // where this host's record of it stands.
        let (floor_words, continuity_lost) = open_utc_floor(
            &mut registry,
            &setup.paths,
            setup.environment_id,
            boot_epoch,
            stored.utc_floor_ms.get(),
        )?;
        let utc_floor = Arc::new(crate::grants::policy::UtcFloor::on(
            floor_words,
            stored.utc_floor_ms.get(),
        ));
        if continuity_lost {
            utc_floor.lose_continuity();
        }
        let mut policy =
            crate::grants::HostPolicy::restore(&stored, authority_revision, Arc::clone(&utc_floor));
        // The policies the owner applied are in a store of their own, read before the catalogue
        // opens so the adapters they allow are in force from its first admission. A file that
        // cannot be read stops the start: a host that came back without the restrictions it was
        // left with would run every adapter. An entry that names no enrolment this host holds is
        // left out and written back so, and a host that cannot write that also stops: an entry
        // that stays could meet an enrolment made later that has its revision, which a registry
        // restored to an earlier state can give it.
        // Whether this host found the policy it holds restored, and nobody has confirmed it: the
        // record of that is read, and written first if the mirror could not be read, before
        // `store_policy` below replaces the mirror and with it the evidence.
        let mut restored_policy = crate::grants::restored::Kept::new(
            crate::grants::restored::file_beside(&setup.paths.registry_database()),
        );
        let policy_waits = Self::wait_for_a_restored_policy(
            &mut restored_policy,
            policy_held.then(|| policy.snapshot()).as_ref(),
            sharing.grants().mirror_unreadable(),
            wall.now_ms(),
        )?;
        policy.set_restored_policy_waits(policy_waits);
        let applied = crate::grants::applied::read(setup.paths.state_dir())?;
        policy.restore_applied_policies(&applied);
        let applied_now = policy.applied_policies();
        if applied_now != applied {
            crate::grants::applied::write(setup.paths.state_dir(), &applied_now)?;
        }
        // Written down again with the revision the registry reached. A start that cannot write it
        // still starts, with its floor owed its record: no decision that reads the clock is taken
        // until a write lands, and a personal grant that never expires is used as before. Stopping
        // instead would leave no daemon at all while the store is full.
        let snapshot = policy.snapshot();
        match sharing.grants().store_policy(&snapshot) {
            Ok(()) => utc_floor.wrote(snapshot.utc_floor_ms.get()),
            Err(error) => {
                eprintln!(
                    "kr-controller: could not write this host's policy at start, so no decision \
                     that reads the clock is taken until it can: {error}"
                );
                utc_floor.could_not_write();
            }
        }
        // The catalogue fetches through the proxy this daemon started with, the endpoint's own,
        // and asks this generation's member set what the workers hold before it makes room. It is
        // opened once the policy is restored, because the adapters the organisations' policies
        // allow are in force from its first admission: a catalogue opened before them would admit
        // every adapter until something put the list in force.
        let opened_store = setup
            .secret_store
            .open(
                kr_ipc::verify::CONTROLLER_SECRET_SERVICE,
                &setup.paths.secrets_dir(),
                kr_crypto::store::KeyOwner::Host,
            )
            .map_err(ControllerError::registry)?;
        let secret_store: Arc<dyn kr_crypto::store::SecretStore> = Arc::from(opened_store.store);
        // The login the proxy is asked for is read now, with the store, before any client is built,
        // so every client holds the one credential and the one verdict.
        let followed_proxy = Self::proxy_of(&started).ok().flatten();
        let (proxy_login, proxy_item) = net::proxy_login::read_item(
            &*secret_store,
            setup.environment_id,
            followed_proxy.as_ref(),
        );
        started.proxy_login = proxy_login;
        started.proxy_item = proxy_item;
        // What this daemon starts services from: the document's sections while the route is open,
        // none while it is closed. The two steps on stored state below take `started.declared`,
        // which a closed route does not empty.
        let served = started.served();
        let plugin_bridge = Arc::new(crate::catalogue::bridge::WorkerBridge::new(generation));
        // The budgets in force from the start, so the limits they set hold every package from
        // the catalogue's first check on, and the disable policy this reading decides, so the
        // first round a worker that outlived the last daemon receives carries it: the cadence that
        // sends it starts below, before the document is accepted.
        let catalogue = Arc::new(
            crate::catalogue::CatalogueModule::open(
                &setup.paths,
                &Self::outbound_of(&started)?,
                Arc::clone(&plugin_bridge) as Arc<dyn kr_plugin_catalogue::BrokerBridge>,
                startup_budgets.or(accepted_budgets).unwrap_or_default(),
                startup_policy.or(accepted_policy),
                policy.adapter_allowlist(),
            )?
            .with_off_the_network_clause(started.route_closed_network_clause()),
        );
        // What the host's local owner may do, as the policy loaded states it: the first value of
        // the standing that every policy put in force after it replaces.
        let local_owner_standing = arc_swap::ArcSwap::from_pointee(
            policy
                .local_owner_standing(kr_protocol::ids::DeviceId::new(setup.environment_id.get())),
        );
        let policy = Arc::new(std::sync::Mutex::new(policy));
        let mut feed = match sharing.grants().stored_feed()? {
            Some(stored) => {
                crate::grants::AuthorityFeed::restore(&stored, started.declared.authority.origin())
            }
            None => crate::grants::AuthorityFeed::new(host_device_id, authority_revision),
        };
        // The registry is the allocator. A feed restored below it would number its next entry with
        // a revision the registry has already used, and would report an old number as the one in
        // force.
        feed.note_revision(authority_revision);
        // This host is the one enrolled host of its own feed: each host's feed is its own, so a
        // record settles once this host has acknowledged it.
        feed.enrol(host_device_id);
        sharing.grants().store_feed(&feed.snapshot())?;
        feed.written();
        let attention = Arc::new(
            crate::attention::AttentionModule::open(&setup.paths, setup.boot_identity.clone())?
                .on_clock(Arc::clone(&shared_clock)),
        );
        let devices = Arc::new(net::devices::DeviceDirectory::open(
            setup.paths.registry_database(),
        )?);
        // The routes of the actions an earlier build claimed in the grant store alone.
        devices.adopt_receipts_as_routes()?;
        // What an earlier build's attention store recorded of the wall clock is taken into this
        // host's one record of it before anything reads that record.
        net::adopt_earlier_attention_clock(
            &devices,
            setup.paths.state_dir(),
            &setup.boot_identity,
            &*shared_clock,
            wall.now_ms(),
        )?;
        // One record of every grant's lifetime, on this daemon's clocks. The network's connections
        // and the owner confirmations they spend ask it, and so does everything else here that
        // decides a grant's time, so no two parts of the host can disagree about one grant.
        let lifetimes = Arc::new(net::lifetimes::GrantLifetimes::new(
            Arc::clone(&devices),
            Arc::clone(&clock),
            Arc::clone(&shared_clock),
            setup.boot_identity.clone(),
            wall.clone(),
            Arc::clone(&utc_floor),
        ));
        // The store decides a grant's time bound at the moment of its effect, on this host's own
        // clocks, under the floor every other decision stands on and from the same anchors.
        sharing
            .grants()
            .bind_host_clock(crate::grants::store::HostClock {
                floor: Arc::clone(&utc_floor),
                wall: wall.clone(),
                lifetimes: Arc::clone(&lifetimes),
            });
        let offline_anchor = net::offline_anchor(
            policy
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .offline_validity(),
            None,
            &lifetimes.anchor_sources(),
        )?;
        // A record for any other synchronisation is one a policy write never reached.
        if let Err(error) = devices
            .forget_offline_anchors_except(offline_anchor.map(|anchor| anchor.synchronised_at_ms()))
        {
            eprintln!("kr-controller: could not forget stale offline bound records: {error}");
        }
        // The offline bound's cell states both of its ends from here, before anything is decided
        // under it.
        {
            let policy = policy
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            lifetimes.hold_offline_anchor(offline_anchor, &policy);
            net::publish_offline_bound(
                policy.offline_cell(),
                policy.offline_validity(),
                offline_anchor,
                clock.now(),
                utc_floor.get(),
            );
        }
        // The automation service carries out its change-set nodes through the change-set service,
        // so it takes that rather than opening anything of its own beside its journal. The grant
        // each definition names is read from the stores this daemon holds and decided under this
        // daemon's own model once the daemon exists, which is where it is bound below.
        let automation = Arc::new(
            crate::automation::AutomationModule::open(
                &setup.paths,
                setup.environment_id,
                Arc::clone(changesets.service()),
                changesets.reports().cloned(),
            )
            .await?,
        );
        let desktop_source: Arc<dyn crate::desktop::DesktopSource> =
            Arc::new(crate::desktop::PlatformDesktop);
        let (initial_desktop, initial_evidence) =
            resolved_desktop(in_force.worker_profile, &boot, desktop_source.as_ref());
        let device_keys = net::host_device_keys(&*secret_store, setup.environment_id)?;
        let host_authorisation_key = *device_keys.authorisation.public();
        // The owner authority is the host's, not the network's: the clock is established through
        // it on a host that never joins one. It keeps the challenges owners answer and the records
        // of what they answered, so the tables it writes exist from the first start, and the
        // network's registration binds the endpoint its listener serves to it.
        net::invitations::prepare(&devices)?;
        // Which refusals of the authority feed stand: the owner authority's pairing records read the
        // word where an owner device's confirmation is spent.
        let feed_refusal = Arc::new(crate::grants::RemoteRefusal::with({
            let policy = policy
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut bits = 0;
            if policy.personal_grants_rest_on_the_feed() {
                bits |= crate::grants::RemoteRefusal::PERSONAL_GRANTS_REST_ON_THE_FEED;
            }
            if policy.restored_policy_waits() {
                bits |= crate::grants::RemoteRefusal::RESTORED_POLICY_WAITS;
            }
            bits
        }));
        // Whether the host is exclusively organisation-managed is the policy's, which the owner
        // authority reads when it decides what the terminal can confirm.
        let exclusive = {
            let policy = Arc::clone(&policy);
            Arc::new(move || {
                policy
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .is_exclusively_managed()
            })
        };
        let owner = Arc::new(
            net::owner::OwnerAuthority::new(
                kr_protocol::ids::DeviceId::new(setup.environment_id.get()),
                *device_keys.transport.public(),
                net::pairing::HostPairingClock::new(&setup.boot_identity),
                net::invitations::InvitationRows::new(
                    Arc::clone(&devices),
                    Arc::clone(&lifetimes),
                    Arc::clone(&feed_refusal),
                ),
            )
            .with_recovery(
                setup.environment_id,
                exclusive,
                Arc::clone(&rights_ceiling),
            ),
        );
        // The host's own sign-in to the managed account service lives in the same store, in a
        // scope of its own. What this host presents an account token for at the managed service,
        // the voice broker, the relay lease service and managed storage, goes through it. A storage
        // service the person runs is reached with an account of its own, in a scope of its own,
        // which is never given to voice or the relay lease service.
        let account = Arc::new(Self::build_host_account(
            &started,
            Arc::clone(&secret_store),
            setup.environment_id,
            setup.paths.runtime_root(),
        ));
        let storage_account = Self::build_storage_account(
            &started,
            &account,
            Arc::clone(&secret_store),
            setup.environment_id,
        )?
        .map(Arc::new);
        // The account that serves the storage service: the managed one for managed storage.
        let storage_role = storage_account.as_ref().unwrap_or(&account);
        // The managed storage service this host uploads its backups to, when its configuration
        // document selects one, and the writer key only this host holds that its uploads are
        // signed with, made the first time one is needed and loaded after that.
        let storage_parts = match served.storage.origin() {
            None => None,
            Some(origin) => {
                let origin = super::clients::selected_origin(
                    &kr_protocol::hostinfo::configuration::STORAGE_ORIGIN,
                    origin,
                )?;
                let writer = kr_crypto::store::load_or_create_backup_writer(
                    &*secret_store,
                    &net::device_key_scope(setup.environment_id),
                )
                .map_err(ControllerError::registry)?;
                Some((origin, writer))
            }
        };
        // The signed release matrix, read only when `relay.origin` is the managed service. The
        // copy a run kept is loaded and verified here, so a build the matrix lists no tier for is
        // known before the lease service is asked for anything, and the gate the lease service
        // asks through is built just below. Nothing is read until the daemon exists.
        let release_matrix = crate::release_matrix::ReleaseMatrixRuntime::for_host(
            &started,
            setup.paths.state_dir(),
            &Self::outbound_of(&started)?,
            release_matrix_timer.unwrap_or_else(|| Arc::clone(&timer)),
        )?;
        // The clients this host holds for its whole life, built here from that document and from
        // nothing a process inherited. They go through the proxy this daemon started with, the
        // endpoint's own, and nothing runs yet: settling comes before the store is reconciled,
        // and the carrier starts after it.
        let release_matrix_closed = started.route_closed.filter(|_| {
            crate::release_matrix::names_the_managed_relay(started.declared.relay.origin())
        });
        let clients = Self::build_service_clients(
            &started,
            &super::clients::ClientParts {
                account: &account,
                host_key: &device_keys.authorisation,
                storage: storage_parts.as_ref().map(|(origin, writer)| {
                    super::clients::StorageParts {
                        origin,
                        writer,
                        binding: backup.binding(),
                        account: storage_role,
                    }
                }),
                release_gate: release_matrix
                    .as_ref()
                    .map(crate::release_matrix::ReleaseMatrixRuntime::gate),
                continuous: Arc::clone(&clock),
            },
        )?;
        let (backup_runtime, relay_parts, backup_production) = match storage_parts {
            None => (None, None, None),
            Some((origin, writer)) => {
                // Kept for the owner's setup, which signs the writer's enrolment with the host's
                // device authorisation key and names the producer by its stored-envelope key.
                let host_owner_key = device_keys.authorisation.clone();
                let producer_key = device_keys.stored_envelope.clone();
                let production = Arc::new(super::backup_production::Production::new(
                    origin.as_str().to_owned(),
                    writer.clone(),
                    device_keys.stored_envelope.clone(),
                    Arc::clone(&timer),
                ));
                let runtime = crate::backup::runtime::BackupRuntime::new(
                    Arc::clone(&backup),
                    &clients,
                    writer.clone(),
                    &origin,
                    Arc::clone(storage_role),
                    Arc::clone(&timer),
                )?;
                // A restore's reads of the same service go through the same proxy and answer to
                // the same record of the delays the service has named. The relay is built once
                // privacy mode's state is published, which every read of it is held to.
                let quiet = runtime.quiet();
                (
                    Some(runtime),
                    Some((
                        origin,
                        writer,
                        quiet,
                        host_owner_key.clone(),
                        producer_key.clone(),
                    )),
                    Some(production),
                )
            }
        };
        // The authority feed this host reads its remote revocations from, when its configuration
        // document selects one. It signs as the host, with the authorisation key its pairings
        // recorded, which is what the feed is addressed by. It goes through the proxy this daemon
        // started with, the endpoint's own. Nothing runs yet.
        let feed_runtime = match served.authority.origin() {
            None => None,
            Some(origin) => {
                let origin = kr_protocol::service::GatewayOrigin::new(origin).map_err(|error| {
                    ControllerError::NotConfigured(format!(
                        "{} in this host's configuration document ({}) is not usable: {error}",
                        kr_protocol::hostinfo::configuration::AUTHORITY_ORIGIN.key,
                        kr_protocol::hostinfo::configuration::FILE_NAME,
                    ))
                })?;
                // The feed's exchanges are made under the deadlines the product ships with. A
                // build with the testing feature lets a suite give others.
                #[cfg(feature = "testing")]
                let deadlines = crate::testing::feed_deadlines()
                    .unwrap_or(crate::authority_feed::FEED_DEADLINES);
                #[cfg(not(feature = "testing"))]
                let deadlines = crate::authority_feed::FEED_DEADLINES;
                let client = crate::authority_feed::managed_client(
                    &origin,
                    Self::outbound_of(&started)?.proxy()?,
                    Arc::new(crate::push::sender::HostSigner::new(
                        device_keys.authorisation.clone(),
                    )),
                    deadlines,
                )?;
                Some(crate::authority_feed::FeedRuntime::new(
                    client,
                    &origin,
                    kr_protocol::ids::DeviceId::new(setup.environment_id.get()),
                    device_keys.authorisation.clone(),
                    device_keys.stored_envelope.clone(),
                    Arc::clone(&timer),
                ))
            }
        };
        // The relay lease service this host asks for a lease for each paired device, when its
        // configuration document selects one. It signs as the host, and names the account the
        // host's sign-in is, because a host key draws on no allowance of its own. It goes through
        // the proxy this daemon started with, the endpoint's own. Nothing runs until the network
        // is up, which is when there is an endpoint to lease and devices to lease for. The record
        // of the leases it holds is opened whether or not a service is selected, and emptied when
        // the service and key it was kept for are not the ones in force now. A document that
        // cannot be used leaves it as it is.
        let lease_record = crate::relay_leases::record::Record::open_for(
            setup.paths.state_dir(),
            &started.declared,
            started.unusable.is_some(),
            device_keys.authorisation.public().as_bytes(),
        )?;
        let relay_keeper = match (served.relay.origin(), clients.relay_leases.as_ref()) {
            (Some(origin), Some(service)) => {
                let origin = super::clients::selected_origin(
                    &kr_protocol::hostinfo::configuration::RELAY_ORIGIN,
                    origin,
                )?;
                Some(crate::relay_leases::RelayKeeper::new(
                    Arc::clone(service),
                    &origin,
                    served.network.relay_only(),
                    Arc::clone(&account),
                    lease_record,
                    Arc::clone(&timer),
                ))
            }
            // No relay lease service is selected, and the builder holds a client of it exactly
            // when one is.
            _ => None,
        };
        // What lists this computer in the account the host signs in at. It signs as the host, goes
        // through the proxy this daemon started with, and asks nothing until the network is up and
        // the host is signed in. The record of what it has told the service is opened whether or
        // not the host can sign in, so the environment's stored formats do not depend on the
        // configuration, and the privacy report can read it.
        let machine_listing_record = Arc::new(crate::machine_listing::record::Record::open(
            setup.paths.state_dir(),
        )?);
        // The two shared starts, `start_on_timer` and `start_on_clocks_and_timer`, give the keeper
        // the suite's own timer. No suite that uses them joins the network today, so no keeper
        // runs there. A suite that joins the network on them must start through
        // `start_on_clocks_and_timers` and give the keeper a held timer of its own, because the
        // keeper asks for a wait at the end of every look.
        let machine_keeper = crate::machine_listing::Keeper::managed(
            &account,
            &device_keys.authorisation,
            &Self::outbound_of(&started)?,
            machine_listing_timer.unwrap_or_else(|| Arc::clone(&timer)),
            Arc::clone(&machine_listing_record),
        );
        // The mailbox this host reads: a remote owner's announcement that the authority feed
        // changed is placed in the mailbox of the service that holds the feed, so the host reads
        // it at the service `authority.origin` names and at none other. It signs as the host and
        // reads the mailbox its own stored-envelope key addresses, through the proxy this daemon
        // started with. Nothing runs until the daemon exists. The record of the items it has
        // accepted is opened whether or not a feed is selected, so the environment's stored
        // formats do not depend on the configuration.
        let mailbox_record = crate::mailbox_reader::record::Record::open(setup.paths.state_dir())?;
        let capability_answers = crate::capability_answers::Record::open(setup.paths.state_dir())?;
        let voice_start_holds = Arc::new(crate::voice_start_holds::Record::open(
            setup.paths.state_dir(),
        )?);
        // The record of own-key calls exists whether or not a key is held or a provider is named,
        // so the environment's stored formats do not depend on the configuration.
        let own_key_calls = Arc::new(crate::voice::own_key_calls::OwnKeyCalls::open(
            setup.paths.state_dir(),
        )?);
        let mailbox_reader = match served.authority.origin() {
            None => None,
            Some(origin) => {
                let origin = kr_protocol::service::GatewayOrigin::new(origin).map_err(|error| {
                    ControllerError::NotConfigured(format!(
                        "{} in this host's configuration document ({}) is not usable: {error}",
                        kr_protocol::hostinfo::configuration::AUTHORITY_ORIGIN.key,
                        kr_protocol::hostinfo::configuration::FILE_NAME,
                    ))
                })?;
                let client = crate::mailbox_reader::managed_client(
                    &origin,
                    Self::outbound_of(&started)?.proxy()?,
                    Arc::new(crate::push::sender::HostSigner::new(
                        device_keys.authorisation.clone(),
                    )),
                )?;
                Some(crate::mailbox_reader::MailboxReader::new(
                    client,
                    &origin,
                    device_keys.stored_envelope.clone(),
                    mailbox_record,
                    mailbox_timer.unwrap_or_else(|| Arc::clone(&timer)),
                ))
            }
        };
        // External destinations' credentials are kept in the same store as this host's own keys,
        // in a scope of their own, and never in the delivery journal.
        let voice_credentials =
            crate::voice::VoiceCredentials::new(Arc::clone(&secret_store), setup.environment_id);
        // The calls on the owner's own key. The provider reads the key from the store for each
        // use, and reaches OpenAI through the proxy this daemon started with, or reaches nothing
        // when no transport can be built. The document decides only whether devices are given it.
        let own_voice = {
            use kr_client::services::own_voice::{
                OwnVoiceProvider, UnreachableTransport, connect_production,
            };
            let proxy = Self::outbound_of(&started)
                .and_then(|route| route.proxy().map(|proxy| proxy.cloned()));
            #[cfg(feature = "testing")]
            let placed = crate::voice::own_key_hooks::transport_for(setup.paths.state_dir());
            #[cfg(not(feature = "testing"))]
            let placed: Option<
                Arc<dyn kr_client::services::own_voice::OwnVoiceTransport>,
            > = None;
            let transport: Arc<dyn kr_client::services::own_voice::OwnVoiceTransport> =
                if let Some(placed) = placed {
                    placed
                } else {
                    match proxy.map_err(|error| error.to_string()).and_then(|proxy| {
                        connect_production(proxy.as_ref()).map_err(|error| error.to_string())
                    }) {
                        Ok(transport) => transport,
                        Err(reason) => {
                            eprintln!("kr-controller: own-key voice has no transport: {reason}");
                            Arc::new(UnreachableTransport)
                        }
                    }
                };
            Arc::new(OwnVoiceProvider::new(
                Arc::clone(&own_key_calls) as Arc<dyn kr_client::services::OwnCallLedger>,
                kr_client::services::CallRegistry::new(Arc::clone(&own_key_calls) as _),
                Arc::new(crate::voice::OwnKey::new(
                    crate::voice::VoiceCredentials::new(
                        Arc::clone(&secret_store),
                        setup.environment_id,
                    ),
                )),
                transport,
                Arc::new(|| kr_ipc::now_ms().get()),
                Arc::clone(&clock),
            ))
        };
        // Calls an earlier run of this daemon left on the owner's key are closed in the
        // background, with starts refused meanwhile, and never inside a start.
        let reconciling = Arc::clone(&own_voice);
        tokio::spawn(async move { reconciling.reconcile_at_start().await });
        let destination_secrets = crate::push::secrets::DestinationSecrets::new(
            Arc::clone(&secret_store),
            setup.environment_id,
        );
        // Kept for the controller, whose `backup.checkpoint` proves this host's key with it.
        let proof_key = device_keys.stored_envelope.clone();
        let delivery = Arc::new(crate::push::DeliveryModule::open(
            &setup.paths,
            device_keys.notification_preview,
            device_keys.stored_envelope,
            destination_secrets.clone(),
        )?);
        // What a paired device's installation was issued is kept in the same store, and taken back
        // here for every push destination the journal holds, before the runtime delivers anything.
        let held_credentials = Arc::new(crate::push::credentials::HeldCredentials::persisted(
            destination_secrets,
        ));
        // The one set the credential store, the delivery service and the controller share: the
        // list moves in one place and every reader sees it. Both are new, so neither has a set
        // already, and a host that went on with two would allow a gateway for some readers and
        // not for others.
        assert!(
            held_credentials.attach_gateways(Arc::clone(&gateways)),
            "the credential store was given its gateways twice"
        );
        assert!(
            delivery.attach_gateways(Arc::clone(&gateways)),
            "the delivery service was given its gateways twice"
        );
        crate::push::load_held_credentials(&delivery, &held_credentials)?;
        // The runtime is built here and started once the daemon exists. Its renewals are proven
        // with this host's own authorisation key, which the installation named when it authorised
        // the host, and an external message's authority is the grant its rule names.
        let delivery_runtime = crate::push::runtime::DeliveryRuntime::new(
            Arc::clone(&delivery),
            held_credentials,
            Arc::new(
                crate::push::authority::GrantedRecipients::new(
                    Arc::clone(&sharing),
                    Arc::clone(&policy),
                    setup.environment_id,
                    Arc::clone(&lifetimes),
                )
                .with_ceiling(Arc::clone(&rights_ceiling)),
            ),
            Arc::new(crate::push::sender::HostSigner::new(
                device_keys.authorisation,
            )),
            crate::push::runtime::Cadence::DEFAULT,
            tokio::runtime::Handle::current(),
        );
        // The mailbox service this host places a preview's encrypted object in, when its
        // configuration document selects one. It is named before a transport is attached, which
        // is what builds the placer that reaches it.
        if let Some(origin) = served.mailbox.origin() {
            let origin = kr_protocol::service::GatewayOrigin::new(origin).map_err(|error| {
                ControllerError::NotConfigured(format!(
                    "{} in this host's configuration document ({}) is not usable: {error}",
                    kr_protocol::hostinfo::configuration::MAILBOX_ORIGIN.key,
                    kr_protocol::hostinfo::configuration::FILE_NAME,
                ))
            })?;
            delivery_runtime.select_mailbox(origin);
        }
        // What the environment's attention store announces is taken on every pass of the runtime,
        // and every announcement it decides is stamped with the privacy state the delivery module
        // publishes its send gate from.
        delivery_runtime.attach_attention(Arc::clone(&attention));
        // And the completed pairings the host's security outbox holds are taken the same way, under
        // a cursor of their own.
        delivery_runtime.attach_pairings(net::invitations::InvitationRows::new(
            Arc::clone(&devices),
            Arc::clone(&lifetimes),
            Arc::clone(&feed_refusal),
        ));
        attention.attach_privacy(delivery.privacy_state().clone());
        // Privacy mode's record comes before anything the subsystems it drives do. It is read and
        // published into the delivery module's send gate here, and whatever it asks for is taken
        // through the backup service, the delivery journal and the descriptions again, before the
        // backup service reconciles, before the delivery runtime starts and before any route is
        // served. A record that cannot be read stops the start: a daemon that cannot say whether
        // privacy mode is on does not start as though it knew. The restore list is driven with
        // the rest, so a list that a crash left with last folders is cleared at this start when
        // privacy mode is on. The list is opened here, with the delivery module's published state
        // in its seams, because the sweep of the shells' folders reads that state.
        let (privacy, descriptions, restore) = {
            let state_dir = setup.paths.state_dir().to_path_buf();
            let backup = Arc::clone(&backup);
            let delivery = Arc::clone(&delivery);
            let transfer = Arc::clone(&transfer);
            tokio::task::spawn_blocking(move || {
                let restore = crate::restore::Restore::open(
                    state_dir.join(crate::restore::RESTORE_FILE),
                    crate::restore::Seams::system(delivery.privacy_state().clone()),
                );
                // Where the file could not be used, the notice stands until the daemon stops (a
                // first write does not clear it), and the log says it once, here.
                if let Some(notice) = restore.notice() {
                    eprintln!("kr-controller: {notice}");
                }
                let descriptions = Arc::new(crate::describe::DescribeModule::open(&state_dir)?);
                let privacy = crate::privacy::EnvironmentPrivacy::open(
                    &state_dir,
                    backup,
                    delivery,
                    Arc::clone(&descriptions),
                    restore.privacy(),
                )?;
                // The transfer service learns how this daemon started before any route is
                // served: a restart-bound reading puts what the store of prompt markers holds
                // behind its restart fence, so a boot that serves no read still leaves it raised.
                transfer.note_restart(privacy.state().now())?;
                // Whatever this reports is carried by the tick from here on.
                let _ = privacy.resume(kr_ipc::now_ms());
                Ok::<_, ControllerError>((Arc::new(privacy), descriptions, restore))
            })
            .await
            .map_err(|_| ControllerError::RegistryUnavailable {
                detail: "the privacy record could not be opened".to_owned(),
            })??
        };
        let (backup_relay, backup_setup) = match relay_parts {
            None => (None, None),
            Some((origin, writer, quiet, owner_key, producer_key)) => {
                let proxy = Self::outbound_of(&started)?.proxy()?.cloned();
                let relay = Arc::new(crate::backup::relay::BackupRelay::new(
                    &origin,
                    proxy.as_ref(),
                    &writer,
                    Arc::clone(storage_role),
                    Arc::clone(&quiet),
                    privacy.state(),
                )?);
                let setup = Arc::new(crate::backup::setup::BackupSetup::new(
                    origin,
                    proxy,
                    writer,
                    owner_key,
                    producer_key,
                    Arc::clone(storage_role),
                    Arc::clone(&backup),
                    quiet,
                ));
                (Some(relay), Some(setup))
            }
        };
        // What a read of the changes since a visit is answered with, when it asks for a summary,
        // is the descriptions module's to keep.
        attention.attach_descriptions(Arc::clone(&descriptions));
        // The authority revision in memory starts from the revision the registry holds, which is
        // the revision the barrier below is built at.
        let copies = Arc::new(super::footing::Copies::new(
            authority_revision,
            Arc::clone(&clock),
            wall.clone(),
            Arc::clone(&utc_floor),
        ));
        let handover = super::host::Handover::on(Arc::clone(&clock));
        let controller = Arc::new_cyclic(|me| Self {
            me: me.clone(),
            registry: Mutex::new(registry),
            directory: Mutex::new(Directory::default()),
            connections: Mutex::new(BTreeMap::new()),
            read_links: std::sync::Mutex::new(BTreeMap::new()),
            slow_closure_watches: Arc::new(
                std::sync::Mutex::new(std::collections::BTreeSet::new()),
            ),
            #[cfg(test)]
            closure_watch_bounds: std::sync::Mutex::new(None),
            openings: std::sync::Mutex::new(BTreeMap::new()),
            task_holds: Arc::new(super::barrier::TaskHolds::default()),
            #[cfg(test)]
            between_the_task_counts: super::barrier::TaskPause::default(),
            #[cfg(test)]
            before_a_task_leaves_the_count: super::barrier::TaskPause::default(),
            proxies: std::sync::Mutex::new(BTreeMap::new()),
            pending: Mutex::new(BTreeMap::new()),
            unwritten_failures: std::sync::Mutex::new(std::collections::BTreeSet::new()),
            reservations: Arc::default(),
            admitted: std::sync::RwLock::new(BTreeMap::new()),
            commit_hold: std::sync::RwLock::new(()),
            ended: std::sync::Mutex::new(Vec::new()),
            #[cfg(test)]
            after_the_ended_are_taken: BlockingPause::default(),
            #[cfg(test)]
            withdrawals_waiting: std::sync::atomic::AtomicUsize::new(0),
            identity,
            secret_store,
            generation,
            paths: setup.paths,
            plugin_bridge,
            admissions_due: Arc::new(tokio::sync::Notify::new()),
            admission_notes: std::sync::Mutex::new(Vec::new()),
            integrations: Arc::new(crate::catalogue::integrations::Integrations::new()),
            agent_program_look: Arc::new(tokio::sync::Semaphore::new(1)),
            accepted_configuration: Mutex::new(accepted_configuration),
            in_force: std::sync::Mutex::new(in_force),
            // Read once, here: what a daemon holds changes with the login that started it and with
            // nothing a person does afterwards, and a session started later must not depend on
            // when it was asked for.
            host_environment: std::sync::Mutex::new(super::create::host_context_variables(
                std::env::vars_os().filter_map(|(name, value)| {
                    Some((name.into_string().ok()?, value.into_string().ok()?))
                }),
            )),
            started,
            platform_settings,
            proxy_start: std::sync::OnceLock::new(),
            proxy_skipped: std::sync::atomic::AtomicBool::new(false),
            proxy_changed: std::sync::atomic::AtomicU8::new(0),
            proxy_watch: std::sync::OnceLock::new(),
            account,
            storage_account,
            rights_ceiling,
            debts: Arc::new(std::sync::Mutex::new(Debts::default())),
            copies,
            debt_pass: Arc::new(tokio::sync::Notify::new()),
            device_watch: Arc::new(tokio::sync::Notify::new()),
            #[cfg(feature = "testing")]
            device_watch_every: std::sync::Mutex::new(DEVICE_WATCH_INTERVAL),
            #[cfg(feature = "testing")]
            device_watch_looks: std::sync::atomic::AtomicU64::new(0),
            #[cfg(feature = "testing")]
            grant_watch_looks: std::sync::atomic::AtomicU64::new(0),
            #[cfg(feature = "testing")]
            privacy_passes: Arc::default(),
            #[cfg(feature = "testing")]
            privacy_tick_waiting: Arc::default(),
            #[cfg(feature = "testing")]
            notice_cursor_unreadable: std::sync::atomic::AtomicBool::new(false),
            #[cfg(feature = "testing")]
            before_presentation_lock: crate::attention::Pause::default(),
            #[cfg(feature = "testing")]
            after_an_organisation_restriction_commits: crate::attention::Pause::default(),
            #[cfg(feature = "testing")]
            after_the_claim: ReadPause::default(),
            #[cfg(feature = "testing")]
            after_a_feed_request_was_carried_out: ReadPause::default(),
            #[cfg(feature = "testing")]
            after_the_retained_lookup: ReadPause::default(),
            #[cfg(feature = "testing")]
            after_the_link: ReadPause::default(),
            #[cfg(feature = "testing")]
            after_the_privacy_check: ReadPause::default(),
            #[cfg(feature = "testing")]
            after_the_stamp: ReadPause::default(),
            #[cfg(feature = "testing")]
            after_the_first_registry_ask: ReadPause::default(),
            #[cfg(feature = "testing")]
            after_the_store_read: ReadPause::default(),
            #[cfg(feature = "testing")]
            after_the_voice_state_was_taken: ReadPause::default(),
            #[cfg(feature = "testing")]
            before_a_door_effect: ReadPause::default(),
            #[cfg(feature = "testing")]
            after_the_pairing_caller: ReadPause::default(),
            #[cfg(feature = "testing")]
            after_a_route_answers: ReadPause::default(),
            #[cfg(feature = "testing")]
            before_a_reply_is_told: ReadPause::default(),
            #[cfg(feature = "testing")]
            before_a_stop_answer_is_written: ReadPause::default(),
            #[cfg(feature = "testing")]
            before_the_policy_lock: ThreadPause::default(),
            #[cfg(feature = "testing")]
            after_the_hold_of_a_feed_refusal: ThreadPause::default(),
            #[cfg(feature = "testing")]
            after_the_lease_is_read: ThreadPause::default(),
            #[cfg(feature = "testing")]
            before_the_shares_lock: ThreadPause::default(),
            #[cfg(feature = "testing")]
            after_the_feed_is_read: ThreadPause::default(),
            #[cfg(feature = "testing")]
            after_the_record_asks_the_feed: ThreadPause::default(),
            #[cfg(feature = "testing")]
            after_the_first_write: ThreadPause::default(),
            #[cfg(feature = "testing")]
            first_writes_reached: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(feature = "testing")]
            after_a_wait_for_room: ThreadPause::default(),
            #[cfg(feature = "testing")]
            before_the_record_begins: ThreadPause::default(),
            #[cfg(feature = "testing")]
            before_the_last_fence_read: ThreadPause::default(),
            #[cfg(feature = "testing")]
            replies_written: std::sync::Mutex::new(Vec::new()),
            #[cfg(feature = "testing")]
            replies_made: std::sync::Mutex::new(Vec::new()),
            #[cfg(feature = "testing")]
            after_a_copy_looked_for_a_claim: ReadPause::default(),
            #[cfg(feature = "testing")]
            after_the_worker_answered: ReadPause::default(),
            #[cfg(feature = "testing")]
            after_a_frame_is_answered: ReadPause::default(),
            #[cfg(feature = "testing")]
            before_the_second_retained_lookup: ReadPause::default(),
            #[cfg(feature = "testing")]
            after_the_automation_admission: ReadPause::default(),
            #[cfg(feature = "testing")]
            after_the_catalogue_answer: ReadPause::default(),
            #[cfg(feature = "testing")]
            before_a_connection_is_registered: ReadPause::default(),
            #[cfg(feature = "testing")]
            before_a_connection_is_deregistered: DeregistrationHold::default(),
            #[cfg(feature = "testing")]
            before_the_lease: ReadPause::default(),
            #[cfg(feature = "testing")]
            after_an_acknowledgement: ReadPause::default(),
            #[cfg(feature = "testing")]
            before_a_pages_limit: ReadPause::default(),
            #[cfg(feature = "testing")]
            before_an_evidence_pass: ReadPause::default(),
            #[cfg(feature = "testing")]
            evidence_pages_limit: std::sync::atomic::AtomicUsize::new(usize::MAX),
            #[cfg(feature = "testing")]
            read_back: std::sync::Mutex::new(None),
            #[cfg(feature = "testing")]
            announcements_sent: std::sync::Mutex::new(Vec::new()),
            #[cfg(feature = "testing")]
            pending_asks: std::sync::Mutex::new(Vec::new()),
            #[cfg(feature = "testing")]
            pass_asks_held: std::sync::atomic::AtomicBool::new(false),
            #[cfg(feature = "testing")]
            reconciliations: std::sync::Mutex::new(Vec::new()),
            #[cfg(feature = "testing")]
            retries_that_recorded_nothing: std::sync::Mutex::new(Vec::new()),
            #[cfg(feature = "testing")]
            challenges_presented: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(feature = "testing")]
            before_the_leases_adopt: crate::attention::Pause::default(),
            #[cfg(feature = "testing")]
            after_the_environment_record_is_taken: crate::attention::Pause::default(),
            #[cfg(feature = "testing")]
            after_the_launch_commands_are_locked: crate::attention::Pause::default(),
            #[cfg(feature = "testing")]
            inside_the_launch_commands_commit: crate::attention::Pause::default(),
            #[cfg(feature = "testing")]
            launch_commands_listed: std::sync::atomic::AtomicU64::new(0),
            #[cfg(feature = "testing")]
            after_the_environment_is_recorded: crate::attention::Pause::default(),
            #[cfg(feature = "testing")]
            environment_observer: std::sync::Mutex::new(None),
            #[cfg(feature = "testing")]
            local_pace: std::sync::Mutex::new(super::local::LocalPace::default()),
            #[cfg(feature = "testing")]
            local_writes_blocked: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(feature = "testing")]
            stop_answer_padding: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(test)]
            before_the_record: ReadPause::default(),
            #[cfg(any(test, feature = "testing"))]
            before_a_barrier_tells: ReadPause::default(),
            #[cfg(test)]
            before_a_worker_is_published: ReadPause::default(),
            #[cfg(test)]
            after_a_start_reads_the_directory: ReadPause::default(),
            #[cfg(test)]
            before_a_proxy_is_opened: ReadPause::default(),
            #[cfg(test)]
            before_a_refusal_is_worded: ReadPause::default(),
            #[cfg(test)]
            before_the_effect: ReadPause::default(),
            #[cfg(test)]
            before_a_reservation_is_looked_up: ReadPause::default(),
            #[cfg(test)]
            before_a_voice_change_claims: ReadPause::default(),
            #[cfg(test)]
            place_lookup_panics: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            after_a_voice_forward_is_held: ReadPause::default(),
            #[cfg(test)]
            before_a_close_asks_for_its_link: ReadPause::default(),
            #[cfg(test)]
            before_a_created_session_is_read: ReadPause::default(),
            #[cfg(test)]
            after_a_worker_is_looked_for_in_vain: ReadPause::default(),
            #[cfg(test)]
            before_a_worker_is_made_known: ReadPause::default(),
            #[cfg(test)]
            after_the_local_access_is_drawn: ReadPause::default(),
            #[cfg(test)]
            before_a_descriptor_is_written: BlockingPause::default(),
            #[cfg(test)]
            after_the_answers_clock_is_proven: BlockingPause::default(),
            #[cfg(test)]
            before_a_capability_check_looks: BlockingPause::default(),
            #[cfg(test)]
            stopped_at: std::sync::Mutex::new(None),
            boot_identity: setup.boot_identity,
            boot_epoch,
            windows: ActionWindowIssuer::with_default_validity(Arc::clone(&clock) as Arc<_>),
            shared_clock,
            leases: {
                let leases =
                    crate::authority::AuthorityBarrier::new(generation, authority_revision);
                leases.recovered(behind_an_owed_fence);
                leases
            },
            identifiers_performing: Default::default(),
            clock,
            wall,
            network: std::sync::OnceLock::new(),
            supervisor,
            plugin_runtime,
            backup,
            clients,
            backup_runtime,
            backup_relay,
            backup_setup,
            backup_production,
            feed_runtime,
            relay_keeper,
            machine_keeper,
            machine_listing_record,
            mailbox_reader,
            release_matrix,
            release_matrix_closed,
            feed_notice_wake: Arc::new(tokio::sync::Notify::new()),
            feed_notice_task: std::sync::OnceLock::new(),
            feed_notice_attempts: tokio::sync::watch::channel(0).0,
            transfer,
            project,
            qualification: std::sync::RwLock::new(qualification),
            catalogue,
            sharing,
            voice: std::sync::OnceLock::new(),
            voice_budgets: std::sync::Mutex::new(super::voice_actions::VoiceBudgets::STATED),
            privacy,
            descriptions,
            delivery,
            voice_credentials,
            own_voice,
            delivery_runtime,
            gateways,
            #[cfg(feature = "testing")]
            effect_wait: crate::testing::effect_wait(),
            devices,
            arrivals: Arc::default(),
            lifetimes,
            owner,
            stored_envelope: proof_key,
            policy,
            local_owner_standing,
            authority_epoch: std::sync::atomic::AtomicU64::new(0),
            feed_refusal,
            restored_policy: tokio::sync::Mutex::new(restored_policy),
            restores_found: std::sync::atomic::AtomicU64::new(0),
            compared_revision: std::sync::atomic::AtomicU64::new(0),
            feed_drain: std::sync::Mutex::default(),
            #[cfg(test)]
            lock_ask: std::sync::Mutex::default(),
            feed_withheld: std::sync::Mutex::default(),
            local_access: super::local_access::LocalAccessState::default(),
            host_authorisation_key,
            utc_floor,
            feed: std::sync::Mutex::new(feed),
            changesets,
            automation,
            sessions_in_force: std::sync::atomic::AtomicU64::new(sessions_in_force),
            description_budgets: std::sync::Mutex::new(description_budgets),
            limits: std::sync::Mutex::new(held_limits),
            earlier_sessions,
            attention,
            agent_tools: tokio::sync::Mutex::new(()),
            worker_program,
            build_id: setup.build_id,
            release: setup.release,
            started_at_ms,
            shell_packages: setup.shell_packages,
            host_resources: std::sync::Mutex::new(super::resources::HostResources::measured()),
            terminal: Arc::from(setup.terminal),
            presentations: Mutex::new(std::collections::HashMap::new()),
            desktop: Mutex::new(DesktopReading {
                context: initial_desktop,
                evidence: initial_evidence,
                revision: recorded_revision.unwrap_or_else(|| CapabilityRevision::new(0)),
                durable_revision: recorded_revision.is_some(),
                records: Vec::new(),
                read_at: std::time::Instant::now(),
            }),
            desktop_source: std::sync::Mutex::new(desktop_source),
            checks: std::sync::Mutex::new(super::capability_checks::Checks::new()),
            capability_answers,
            voice_start_holds,
            inhibitor: Mutex::new(Inhibitor::new()),
            demand_scan: Mutex::new(DemandScan::default()),
            metrics: Arc::new(kr_protocol::metrics::Recorder::new(
                kr_ipc::install::measured_environment(),
            )),
            finalising: Mutex::new(()),
            known_closures: std::sync::Mutex::new(BTreeMap::new()),
            #[cfg(feature = "testing")]
            registry_write_stall: super::close::RegistryWriteStall::default(),
            removing_closed: Arc::new(Mutex::new(())),
            crash_flights: std::sync::Mutex::new(std::collections::HashMap::new()),
            left_by_an_earlier_boot: std::sync::Mutex::new(std::collections::BTreeSet::new()),
            restore,
            collection: crate::collection::Collection::default(),
            handover,
            machine,
            lock,
        });
        // The attention store reads the wall clock through the host's one decision about it.
        controller
            .attention
            .attach_clock(Arc::new(super::attention_reach::AttentionClock(
                Arc::downgrade(&controller),
            )));
        // A step that wrote the machine group record and ended before its receipt has its answer
        // kept from the record before anything is served, so no later step can take it away. A
        // record that cannot be settled now does not stop the daemon: every step and every retry
        // of that step settles it again first, and is refused or left unanswered while it cannot.
        if let Err(error) = controller.settle_machine_record().await {
            eprintln!(
                "kr-controller: an earlier machine group change could not be settled at start: {error}"
            );
        }
        // Bound before anything can reach the module: from here on a workflow's grant is decided
        // under this daemon's policy, its configured ceiling and its clock model, and a node's
        // change-set write is held under this daemon's registry.
        controller.automation.bind(Arc::downgrade(&controller));
        // Reconnecting is not only verifying. A replacement daemon has to present the generation it
        // advanced to, because that is what fences the daemon it replaced.
        // The sessions of earlier builds are noted to the transfer service before anything else
        // looks at one, and before any sweep: it cannot know which of their drafts their workers
        // were sent.
        controller
            .transfer
            .note_sessions_of_earlier_builds(&controller)
            .await?;
        let directory = {
            let mut registry = controller.registry.lock().await;
            // A session with a closure has no worker to restore, and nothing of it is left to find
            // before anything reads it. A row an earlier build's recovery wrote beside the closure
            // is removed (a repair of earlier builds' registries, which goes with
            // `Registry::forget_workers_of_closed_sessions`). A descriptor beside a closure is
            // retired at every start, whether or not a row is beside it: a stop between its write
            // and the section that looks for a closure, a removal that was refused, and a stop
            // inside the closure's tail each leave one, and nothing running repeats any of them.
            let mut closed: std::collections::BTreeSet<SessionId> = registry
                .forget_workers_of_closed_sessions()?
                .into_iter()
                .collect();
            for entry in kr_ipc::descriptor::read_all(&controller.paths)? {
                if let Ok(descriptor) = entry.descriptor
                    && registry.closure(descriptor.session_id)?.is_some()
                {
                    closed.insert(descriptor.session_id);
                }
            }
            for session_id in closed {
                if let Err(error) = kr_ipc::descriptor::retire(&controller.paths, session_id) {
                    eprintln!(
                        "kr-controller: the descriptor of the closed session {session_id} could \
                         not be removed: {error}"
                    );
                }
            }
            Directory::rebuild(&controller.paths, &registry, &controller.reconnect()).await?
        };
        *controller.directory.lock().await = directory;
        // Every worker this daemon has just reconnected to is told what the host's local owner may
        // do before anything is served: a bound that carried a lease did not survive the daemon
        // that held it, and the new generation says what it is. A worker that cannot be told yet
        // is told again by the publisher, which runs from here on.
        controller.tell_workers().await;
        controller.start_local_access_publisher();
        // Every reservation whose claim was consumed and every recorded worker is a member of the
        // plugin admissions' set before anything is served, each pending until it reports.
        controller.seed_admission_members().await?;
        // A reboot ends every live execution, of either profile. Sessions published in an earlier
        // boot are closed with that as their reason before anything tries to recover them, so the
        // record says the host restarted rather than that a worker died for reasons unknown.
        controller.close_previous_boot().await?;
        controller.recover_reservations().await?;
        // And what is left alive after recovery is registered as the writers it is, before
        // anything is served: a capture that holds a repository still has to count the sessions
        // an earlier daemon started in it.
        controller.register_the_sessions_found_alive().await?;
        // Recovery has settled every reservation it can, so what is left under the workers
        // directory that no session claims is nothing's.
        controller.sweep_worker_dirs().await?;
        // Before this daemon serves anything, so no job a create of its own defines is looked at.
        controller.retire_ended_jobs().await;
        // The workers recovery reached are sent their admissions from here on, and every member
        // that is pending or not confirmed ended is asked about on a cadence.
        controller.start_admissions_cadence();
        // A fence this environment recorded and never saw answered is announced again, to the
        // workers this daemon has just reconnected to. The debt is durable, so a daemon that
        // stopped between raising a fence and hearing every answer comes back still owing it; the
        // announcement is how a worker that has since acknowledged, or since ended, settles it.
        if controller.registry.lock().await.fence_owed()?.is_some() {
            controller.announce_authority_revision().await?;
        }
        // Every fence debt on disk is owed a barrier: its restriction took effect before the stop,
        // or never will. They are published before anything is served, a barrier is raised for
        // them now, and the pass raises one again until it lands.
        {
            let owed = controller.sharing.grants().fence_owed()?;
            let mut debts = controller.debts();
            for debt in owed {
                debts.published.insert(
                    debt,
                    Published {
                        reach: Reach::Host,
                        covered: false,
                    },
                );
            }
            controller.copies.note_debts(!debts.published.is_empty());
        }
        if let Err(error) = controller.raise_owed_barrier().await {
            eprintln!(
                "kr-controller: the barrier this host owes from before it stopped could not be \
                 raised yet, so nothing is admitted or forwarded until it is: {error}"
            );
        }
        controller.start_debt_pass(passes);
        controller.recover_what_workers_hold(recorded_workers);
        // A document this environment has not accepted is put through acceptance here rather than
        // left for whoever reads next. What it owes can include fencing dispatch, and work must not
        // be dispatched under an authority that a document already written on this disk withdrew.
        // Nothing here can fail the start: acceptance reports what it could not do in the value it
        // returns, the durable record is advanced only once every effect landed, and an acceptance
        // that got nowhere is attempted again by the next one.
        if unaccepted {
            let accepted = controller.accept_configuration().await;
            // A fence this document owes has to be up before anything can be dispatched under the
            // authority it withdrew, so a start that could not raise one does not go on to serve.
            // Failing to *record* an acceptance whose effects all landed is a different thing: the
            // effects are in force, and the next start derives them again.
            if !accepted.effects_applied {
                let problem = accepted
                    .not_in_force
                    .clone()
                    .unwrap_or_else(|| Sentence::new().stated("the reason was not recorded"));
                return Err(ControllerError::Configuration(format!(
                    "this environment's configuration document could not be put into force: \
                     {problem}"
                )));
            }
        } else if let Some(problem) = controller
            .apply_push_gateways(&controller.configuration())
            .await
        {
            // A document that needed no acceptance still names the gateways that may be used, and
            // a credential held for one it does not list is let go of before anything is
            // delivered. A host that cannot write down what it owes that gateway does not serve.
            return Err(ControllerError::Configuration(format!(
                "this environment's configuration document could not be put into force: {problem}"
            )));
        }
        // The proxy is asked once, here: after every refusal this start makes of its own document
        // and before anything is sent through the proxy that this start does not own.
        controller.check_proxy().await;
        controller.start_voice();
        // Every session the attention store reads: the live ones over their workers, and the ones
        // whose closure an earlier daemon recorded and which the store has not finished yet.
        controller.start_attention().await?;
        // And every session's facts for the descriptions, over the workers the directory holds.
        controller.start_descriptions().await?;
        // What the authority feed answered an earlier run, put right for the feed this host reads
        // now: a removal stands for the feed that answered it and for no other, so an owner who
        // pointed the host at another feed, or at none, has the grants that rest on the feed back
        // before anything remote is decided, and a host whose feed removed it refuses them before
        // delivery decides anything on them. A document the host cannot use points it nowhere, so
        // it leaves the removal as it was.
        let removed = controller
            .authority_feed_at_start(
                &controller.started.declared,
                controller.started.unusable.is_some(),
            )
            .await?;
        // Backup work an earlier daemon left unfinished is resolved before anything can add to it:
        // what is still authorised goes back in hand, what is not is cancelled, and a publication
        // that left this host and was never answered is recorded as unknown rather than guessed at.
        {
            // What an earlier run sent to the storage service and never saw answered is asked
            // about first, for a few seconds at most, so that reconciliation finishes a generation
            // the service holds rather than recording it as one this host cannot establish.
            if let Some(runtime) = &controller.backup_runtime {
                runtime.settle(crate::backup::runtime::SETTLE_BUDGET).await;
            }
            let backup = Arc::clone(&controller.backup);
            let now_ms = kr_ipc::now_ms();
            tokio::task::spawn_blocking(move || backup.reconcile(now_ms))
                .await
                .map_err(|_| ControllerError::RegistryUnavailable {
                    detail: "the backup service could not be reconciled".to_owned(),
                })??;
            // A pass that was stopped between writing a file and the row that names it left a
            // file nothing accounts for. It is removed by its name here, before any pass of this
            // run can stage another, and what a row names is left alone.
            // A sweep that fails does not stop the daemon: the producer sweeps again before every
            // pass and stages nothing until it has.
            let backup = Arc::clone(&controller.backup);
            if !matches!(
                tokio::task::spawn_blocking(move || backup.remove_unclaimed_staging()).await,
                Ok(Ok(_))
            ) {
                eprintln!(
                    "kr-controller: the backup staging directory could not be swept at start"
                );
            }
            // And then the outbox is carried, for as long as the daemon runs.
            if let Some(runtime) = &controller.backup_runtime {
                runtime.run();
            }
        }
        // A device whose grant runs out while the daemon runs is no longer paired, and its
        // destination, the credential held for it and the authorisation behind it end with that,
        // as they do at its unpairing. Whatever finds the end writes it down, and the writing
        // wakes the watch that ends it: the finder may hold a lock the ending needs, so it starts
        // nothing itself.
        controller.start_device_watch();
        // A terminal profile change that waits for its program to quit is made when the program has
        // quit: the host runs the command that works from the record.
        crate::terminal_profile_watch::start(controller.paths.state_root().to_path_buf());
        // Delivery the same way: what an earlier daemon left on the wire becomes an outcome
        // nobody knows, and what is no longer authorised is taken back, before a pass can claim
        // anything. The loop then drives the outbox until the daemon goes.
        controller.delivery_runtime.start().await;
        // Privacy mode's tick from here on: what the record owes is retried, and each worker the
        // environment's generation has not reached yet is told it.
        controller.start_privacy_tick();
        // A key update that stopped between its two stores is finished here, from the one that
        // took it first. A daemon that cannot write its own device directory does not start as
        // though it had: the next start tries again, and nothing serves a device from a directory
        // behind the journal in the meantime.
        controller.recover_preview_keys()?;
        controller.recover_push_destinations()?;
        // Every closure the registry holds is known to the transfer journal before anything is
        // served, so a binding for a closed session is refused from the first request.
        crate::transfer::end_the_insertions_of_closed_sessions(&controller).await?;
        // And no invitation waits over a session that has closed, so an issuer is told which
        // are withdrawn from the first request. This is tidying: a store that cannot be read or
        // written now is tried again at the next start, and a redeem of such an invitation is
        // refused meanwhile.
        if let Err(error) = controller
            .withdraw_the_invitations_of_closed_sessions()
            .await
        {
            eprintln!(
                "kr-controller: the invitations waiting over closed sessions could not be \
                 withdrawn at start: {error}"
            );
        }
        crate::transfer::serve(&controller)?;
        // What closed sessions retain is collected from here on, beginning at once: a daemon that
        // starts over sessions that closed days ago finds their output and receipts past their
        // bounds.
        crate::collection::serve(&controller)?;
        // The owner's setting is the owner's setting across a restart. A daemon that waited for a
        // client to ask before it looked would leave an enabled setting doing nothing until
        // somebody happened to run a command.
        let _ = controller.power_state().await;
        controller.start_feed_notices(Arc::clone(&timer));
        // The carrier of the authority feed starts before the network does, so the first
        // connection to arrive finds a synchronisation to wait for.
        if let Some(runtime) = &controller.feed_runtime {
            if removed {
                runtime.found_removed();
            }
            runtime.run(&controller);
        }
        // What a remote owner announces to the host's mailbox is read from here on, and wakes the
        // carrier above. The devices it opens an item against are the ones this host has paired.
        if let Some(reader) = &controller.mailbox_reader {
            reader.run(&controller, Arc::clone(controller.devices()));
        }
        // The first read of the signed release matrix runs on its own task: the daemon never waits
        // for it.
        if let Some(runtime) = &controller.release_matrix {
            runtime.run(&controller);
        }
        // Every grant that has no start point is given this start, and every grant whose point is in
        // a boot the host can no longer tell apart is given a new one; a grant that names sessions
        // is given it only when the host holds the worker of every one of them at that moment. It
        // runs here, once the controller exists and before the network serves its first device
        // request, and it does not depend on the network: a host that is not on it has devices
        // too.
        controller.give_starts_at_start().await;
        // The network comes up last. A paired device must not reach a daemon that has not yet
        // recovered its reservations and rebuilt its worker directory, because it would be told
        // that sessions this host is running do not exist. Registering it also lends the project
        // service this host's owner, its owner devices, for its location decisions.
        //
        // What it joins is the configuration document's network section, read when this daemon
        // started: a selection that cannot be used stops the start with its key named, rather than
        // leaving a host that looks up and cannot be reached.
        //
        // A proxy that asked for a login this host does not hold, refused the one it holds or asks
        // for a method this host does not send is not joined through: the daemon starts, serves its
        // local socket and says why in the doctor.
        let proxy = match Self::outbound_of(&controller.started)? {
            crate::config::Outbound::Through(proxy) => Some(proxy),
            _ => None,
        };
        let served = controller.started.served();
        let skipped = served.network.joins()
            && (matches!(
                controller.proxy_start.get(),
                Some(
                    crate::config::ProxyStart::NeedsLogin
                        | crate::config::ProxyStart::LoginRefused
                        | crate::config::ProxyStart::SchemeUnsupported
                )
            ) || proxy
                .as_ref()
                .and_then(|proxy| proxy.login())
                .is_some_and(|login| login.stopped().is_some()));
        if skipped {
            controller
                .proxy_skipped
                .store(true, std::sync::atomic::Ordering::SeqCst);
        } else if let Some(setup) = net::NetworkSetup::from_configuration(
            served.network,
            Arc::clone(controller.secret_store()),
            proxy,
        )? {
            net::register(&controller, setup).await?;
        }
        // Unattended workflow execution starts last. The journal was recovered when the module
        // was opened, but nothing it holds runs until every gate above has passed, the
        // configuration put into force among them: a withdrawal it made may owe a fence that has
        // to be up before anything is dispatched, and a start that fails anywhere above executes
        // nothing at all.
        controller.automation.start();
        // What the host makes of its own state is made from here, for as long as the daemon runs.
        // A pass that is due begins within moments of this, and a start that failed above would
        // leave it running with nothing to tell it to stop, so it starts after every step that can
        // fail.
        controller.start_backup_production();
        Ok(controller)
    }

    /// What this host reads of the login its proxy asks for, from live state: the start's check,
    /// the verdict, whether the network endpoint finished closing and whether the stored login
    /// changed since the start.
    #[must_use]
    pub(crate) fn proxy_reading(&self) -> crate::config::ProxyReading {
        use std::sync::atomic::Ordering::SeqCst;

        let login = self.started.proxy_login.as_ref();
        crate::config::ProxyReading {
            start: self.proxy_start.get().copied().unwrap_or_default(),
            item: self.started.proxy_item,
            stopped: login.is_some_and(|login| login.stopped().is_some()),
            unsupported: login.is_some_and(kr_transport::proxy::ProxyCredential::unsupported),
            closed: self
                .network
                .get()
                .is_some_and(|network| network.proxy_closed()),
            skipped: self.proxy_skipped.load(SeqCst),
            registered: self.network.get().is_some(),
            changed: match self.proxy_changed.load(SeqCst) {
                1 => crate::config::ProxyChange::Stored,
                2 => crate::config::ProxyChange::Cleared,
                _ => crate::config::ProxyChange::None,
            },
        }
    }

    /// Asks the proxy once, with the login this host holds, and says what it answered.
    ///
    /// It runs only when the route goes through a proxy. The anchors are read only when the network
    /// section joins, and a failed read, a deadline or an answer this host cannot read leaves the
    /// state unchecked: the start then goes on as it would without the check, and a section that
    /// joins still ends the start with the anchors' own error where the network starts. A host
    /// that holds a login also starts the watch that checks again after a request fails in a way
    /// that may be a refusal.
    async fn check_proxy(self: &Arc<Self>) {
        let Ok(crate::config::Outbound::Through(proxy)) = Self::outbound_of(&self.started) else {
            return;
        };
        let timing = net::proxy_login::timing_of_the_start();
        let anchors = net::proxy_login::read_anchors(self.started.served().network);
        let tls = anchors
            .as_ref()
            .ok()
            .and_then(|anchors| net::proxy_login::proxy_tls(anchors).ok());
        let state = match (net::proxy_login::start_target(&self.started), &tls) {
            (None, _) => crate::config::ProxyStart::NoTarget,
            (Some(_), None) => crate::config::ProxyStart::Unchecked,
            (Some(target), Some(tls)) => {
                net::proxy_login::check(&proxy, &target, tls, timing.deadline).await
            }
        };
        let _ = self.proxy_start.set(state);
        if let Some(tls) = tls
            && let Some(watch) = net::proxy_login::Watch::start(proxy, tls, timing)
        {
            let _ = self.proxy_watch.set(watch);
        }
    }

    /// Starts the watch that ends the push destination of every device that is no longer paired,
    /// which runs until the daemon goes.
    ///
    /// It runs when an expiry is written down and every [`DEVICE_WATCH_INTERVAL`] besides. The
    /// second is what finds a grant that ran out while nothing asked about it, and what tries
    /// again an ending that failed: the expiry is on record by then, so nothing writes it a second
    /// time to wake the first.
    fn start_device_watch(self: &Arc<Self>) {
        let woken = Arc::clone(&self.device_watch);
        self.lifetimes()
            .pending_expiry()
            .on_recorded(move |_device| woken.notify_one());
        let woken = Arc::clone(&self.device_watch);
        let daemon = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                let Some(every) = daemon.upgrade().map(|held| held.device_watch_interval()) else {
                    return;
                };
                let _ = tokio::time::timeout(every, woken.notified()).await;
                // The daemon is held for the length of one pass, and let go of across the wait.
                let Some(held) = daemon.upgrade() else {
                    return;
                };
                let looked = Arc::clone(&held);
                if let Ok(Err(error)) =
                    tokio::task::spawn_blocking(move || looked.recover_push_destinations()).await
                {
                    eprintln!(
                        "kr-controller: the paired devices' destinations were not looked at: {error}"
                    );
                }
                #[cfg(feature = "testing")]
                held.device_watch_looks
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        });
    }

    /// How long the watch over paired devices waits between two looks.
    fn device_watch_interval(&self) -> std::time::Duration {
        #[cfg(feature = "testing")]
        {
            *self
                .device_watch_every
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        }
        #[cfg(not(feature = "testing"))]
        {
            DEVICE_WATCH_INTERVAL
        }
    }

    /// Makes the watch over paired devices look every `every` from now on, and look now. For this
    /// host's own tests.
    #[cfg(feature = "testing")]
    pub fn watch_devices_every(&self, every: std::time::Duration) {
        *self
            .device_watch_every
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = every;
        self.device_watch.notify_one();
    }

    /// How many looks the watch over paired devices has finished. For this host's own tests.
    #[cfg(feature = "testing")]
    pub fn device_watch_looks(&self) -> u64 {
        self.device_watch_looks
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// How many looks at the grants a connection stands on have found them standing, counted over
    /// every connection: one is counted when a connection has looked and goes on to wait for the
    /// next. For this host's own tests.
    #[cfg(feature = "testing")]
    pub fn grant_watch_looks(&self) -> u64 {
        self.grant_watch_looks
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Counts a look at the grants a connection stands on that found them standing.
    #[cfg(feature = "testing")]
    pub(crate) fn note_grant_watch_look(&self) {
        self.grant_watch_looks
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// Starts privacy mode's tick, which runs until the daemon goes.
    ///
    /// The tick holds the daemon weakly, and holds it at all only while it reads the directory and
    /// the registry and while it reaches a worker's connection, which is bounded. The record's own
    /// work runs on a blocking task that holds only the record, and a worker is told over its
    /// connection alone, so a pass waiting for a blocking thread or for a worker's answer keeps
    /// nothing of the daemon, and nothing of its environment's lock.
    ///
    /// It passes every [`PRIVACY_TICK`] while the record has anything for it to do. While it has
    /// nothing ([`EnvironmentPrivacy::is_dormant`]: privacy mode has never been on, nothing is
    /// owed and no launch is under way) it waits for the record to say that has changed.
    fn start_privacy_tick(self: &Arc<Self>) {
        let daemon = Arc::downgrade(self);
        let changed = self.privacy.changed();
        let signals = self.backup.signals();
        let privacy = Arc::downgrade(&self.privacy);
        #[cfg(feature = "testing")]
        let (passes, waiting) = (
            Arc::clone(&self.privacy_passes),
            Arc::clone(&self.privacy_tick_waiting),
        );
        tokio::spawn(async move {
            let mut ticks = tokio::time::interval(PRIVACY_TICK);
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut dormant = false;
            loop {
                #[cfg(feature = "testing")]
                waiting.store(dormant, std::sync::atomic::Ordering::SeqCst);
                // A backup production pass that ended lets the cleanup it held up go on at once.
                tokio::select! {
                    () = wait_for_the_next_pass(dormant, &changed, &mut ticks) => {}
                    () = signals.lease_ended.notified(), if !dormant => {
                        if let Some(privacy) = privacy.upgrade() {
                            privacy.retry_backup_cleanup();
                        }
                    }
                }
                #[cfg(feature = "testing")]
                waiting.store(false, std::sync::atomic::Ordering::SeqCst);
                let Some(quiet) = privacy_pass(&daemon).await else {
                    return;
                };
                dormant = quiet;
                #[cfg(feature = "testing")]
                passes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        });
    }

    /// How many passes privacy mode's tick has finished. For this host's own tests.
    #[cfg(feature = "testing")]
    pub fn privacy_passes(&self) -> u64 {
        self.privacy_passes
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Whether privacy mode's tick is waiting for its record, which says it needs nothing of the
    /// tick, rather than for its period. For this host's own tests.
    #[cfg(feature = "testing")]
    pub fn privacy_tick_waits_for_the_record(&self) -> bool {
        self.privacy_tick_waiting
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// How this host's connections to services leave it: through the proxy the route names, which
    /// is the configuration document's `network.proxy_url` as this daemon read it when it started
    /// or, when the document names none and asks to follow them, the proxy this machine's own
    /// settings name; directly when neither names one; and not at all when the document could not
    /// be used, because the proxy it may have named is not known, or when the setting the platform
    /// holds cannot be followed or read. Nothing goes around a proxy that is named and cannot be
    /// used.
    ///
    /// It is the reading the network endpoint was built from, so the endpoint, the rendezvous,
    /// delivery and mail submission, the managed voice broker and account service, backups to the
    /// managed storage service, the authority feed, the model's files and the plugin catalogue
    /// never go through two different routes, and an edit applies to all of them at the next
    /// start.
    ///
    /// # Errors
    ///
    /// Returns [`ControllerError::InvalidArgument`] naming `network.proxy_url` when the address it
    /// holds is not one this host can use as a proxy.
    pub fn started_outbound(&self) -> Result<crate::config::Outbound> {
        Self::outbound_of(&self.started)
    }

    /// What this daemon read when it started: the document's sections, the platform's reading and
    /// the route they gave.
    #[must_use]
    #[cfg(any(test, feature = "testing"))]
    pub const fn startup(&self) -> &crate::config::Started {
        &self.started
    }

    /// The route `started` selects, read as the network endpoint reads it: closed, or through the
    /// proxy the document names or the one this host follows from its machine's settings, with the
    /// login stored for that proxy, or direct.
    pub(super) fn outbound_of(started: &crate::config::Started) -> Result<crate::config::Outbound> {
        use crate::config::Outbound;

        if let Some(unusable) = &started.unusable {
            return Ok(Outbound::Closed(unusable.outbound_refusal()));
        }
        if let Some(closed) = &started.route_closed {
            return Ok(Outbound::Closed(closed.refusal()));
        }
        Ok(match Self::proxy_of(started)? {
            Some(proxy) => Outbound::Through(match &started.proxy_login {
                Some(login) => proxy.with_login(login.clone()),
                None => proxy,
            }),
            None => Outbound::Direct,
        })
    }

    /// The proxy the route of `started` goes through, when it goes through one: the document's
    /// own, or the one the platform names when the document follows it.
    fn proxy_of(
        started: &crate::config::Started,
    ) -> Result<Option<kr_transport::config::ProxyUrl>> {
        use net::platform_proxy::Followed;

        match &started.followed {
            Followed::NotFollowed => net::config::proxy_of(&started.declared.network),
            Followed::Through(proxy, ..) => Ok(Some(proxy.clone())),
            Followed::Direct(..) | Followed::Closed(_) => Ok(None),
        }
    }

    /// What this machine's proxy settings hold now, read in a blocking task through `settings`:
    /// the start reads them once, when its document follows them, and the doctor reads them
    /// again. A reader that panics reads as a store that could not be read, which closes the
    /// route.
    pub(super) async fn read_the_platform(
        settings: Arc<dyn net::platform_proxy::PlatformSettings>,
    ) -> net::platform_proxy::Reading {
        use net::platform_proxy::{Raw, Reading, Source};

        tokio::task::spawn_blocking(move || settings.read())
            .await
            .unwrap_or(Reading::Read(Raw::Unreadable(Source::Platform)))
    }

    /// Closes every session recorded in an earlier boot.
    ///
    /// A reboot ends the live executions of both profiles: a desktop-bound worker went with its
    /// login session and a headless one went with the machine. The record says the host restarted,
    /// which is what happened, rather than describing a worker that vanished.
    ///
    /// The boot this environment last ran in is kept in its own state directory, beside the
    /// registry, because that is the only place that survives what a reboot removes. A runtime
    /// directory does not: on most hosts it is cleared with the boot it belonged to, taking the
    /// published descriptors with it, so a daemon that compared descriptors would find nothing to
    /// compare after exactly the event it was looking for.
    ///
    /// The record is made current by every start, whatever this one left undone. A session it
    /// could not close yet is remembered for as long as this daemon runs, and is closed when its
    /// dead worker is next reconciled. A daemon that starts again in this boot finds the sessions
    /// this boot made running, and no record that says otherwise.
    async fn close_previous_boot(&self) -> Result<()> {
        let path = self.paths.state_dir().join(BOOT_FILE);
        let current = kr_cbor::to_canonical_vec(&self.boot_identity)
            .map_err(|error| ControllerError::registry(error.to_string()))?;
        let bytes = kr_ipc::paths::read_owner_only_file(&path, BOOT_FILE_LIMIT)?;
        // A host with no record has not run here before, so there is nothing of an earlier boot to
        // close. A record that is there and does not decode is a damaged file rather than a boot,
        // and closing live sessions on the strength of one would be closing them for no reason.
        // Either way the record is written again below.
        let recorded = bytes.as_deref().and_then(|bytes| {
            kr_cbor::from_canonical_slice::<kr_protocol::identity::BootIdentity>(
                bytes,
                &kr_cbor::Limits::DEFAULT,
            )
            .ok()
        });
        if recorded.is_some_and(|recorded| recorded != self.boot_identity) {
            let rows = {
                let registry = self.registry.lock().await;
                registry.workers()?
            };
            for row in rows {
                // The worker went with the boot it was in: a boot that is not this one ended
                // every process in it, which is what the boot record establishes and what the
                // kernel may still decline to say about any one of them. So the closure is
                // recorded either way.
                //
                // The recovery pass is not. It opens the session's stores, so it runs only where
                // the kernel confirms the death, and where it does not the store is left exactly
                // as it is. Nothing reads it afterwards either: writing the closure removes the
                // worker row and retires the descriptor, so the closure carries the fact itself,
                // and a session whose closure names a worker this host never saw end is refused
                // every archive read, rather than served an incomplete one, until the process its
                // launch ran is shown to have ended.
                let archive = self.archive();
                let ownership = archive.take_ownership(
                    row.session_id,
                    row.display_number,
                    &row.process_identity,
                );
                // A worker the kernel says is running did not come from the boot that ended: the
                // record of that boot is no evidence about it, and it is not the host's restart
                // that closes it. It stays in the directory, to be reached like any other.
                if matches!(
                    ownership,
                    Err(crate::archive::OwnershipRefusal::WorkerAlive { .. })
                ) {
                    continue;
                }
                self.directory.lock().await.remove(row.session_id);
                // Another recovery of this session is under way, or the stores cannot be taken
                // safely yet (the worker's endpoint cannot be removed, or the lock cannot be
                // made). The session keeps its worker row and is closed later, when its worker is
                // found gone again: a closure written here over a death that was not validated
                // would be written over its stores, and it would refuse every read of the session
                // for good. It is remembered here as one of the earlier boot, so that closing it
                // later gives the reason it has.
                if matches!(
                    ownership,
                    Err(crate::archive::OwnershipRefusal::Held { .. }
                        | crate::archive::OwnershipRefusal::Unfenced { .. }
                        | crate::archive::OwnershipRefusal::LockUnavailable { .. })
                ) {
                    self.left_by_an_earlier_boot
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .insert(row.session_id);
                    continue;
                }
                if let Ok(ownership) = &ownership {
                    let _ = archive.recover_journal(ownership);
                }
                self.record_final(
                    row.session_id,
                    ClosureReason::HostShutdown,
                    &row.process_identity,
                    &crate::archive::Fenced::nothing(row.session_id),
                    if ownership.is_ok() {
                        Death::Confirmed
                    } else {
                        Death::Unconfirmed
                    },
                )
                .await?;
                // Held to here, so that nothing else recovers or collects the session while its
                // closure is written.
                drop(ownership);
            }
        }
        // The restore list is frozen as the offer only now, and what it is frozen on is the
        // registry and the kernel, never the boot file. First every closure that the registry holds
        // for a listed session reaches the list, whoever recorded it and whenever: a stop between
        // the registry's write and the list's own call leaves the list behind the registry, and a
        // session that was closed on request must not be offered. Then what lives is what the
        // kernel says runs: a worker's row that is still there is no evidence, since a boot file
        // that is missing or damaged closes nothing above.
        let closures = {
            let registry = self.registry.lock().await;
            let mut closures = Vec::new();
            for session_id in self.restore.listed() {
                if let Some(closure) = registry.closure(session_id)? {
                    closures.push(closure);
                }
            }
            closures
        };
        for closure in &closures {
            self.restore.closed(
                closure.session_id,
                closure.reason,
                closure.closed_at_ms.get(),
            );
        }
        let rows = {
            let registry = self.registry.lock().await;
            registry.workers()?
        };
        let alive = {
            let left = self
                .left_by_an_earlier_boot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            rows.into_iter()
                .filter(|row| !left.contains(&row.session_id))
                .filter(|row| {
                    matches!(
                        kr_ipc::identity::process_state(&row.process_identity),
                        kr_ipc::identity::ProcessState::Running
                    )
                })
                .map(|row| row.session_id)
                .collect::<std::collections::BTreeSet<SessionId>>()
        };
        // The sweep of the shells' folders reads each listed session's root process. The identity of
        // a session that a worker of an earlier run of this boot still holds is in the description
        // that the worker gave when this start reached it; a worker with none is not read.
        {
            let directory = self.directory.lock().await;
            for session_id in self.restore.listed() {
                if let Some(identity) = directory.root_process(session_id) {
                    self.restore.rooted(session_id, identity);
                }
            }
        }
        self.restore.begin(&self.boot_identity, &alive);
        // The boot this daemon runs in is recorded whatever was left, so that a start in this boot
        // never reads a session this boot made as one of an earlier boot.
        if bytes.as_deref() != Some(current.as_slice()) {
            kr_ipc::paths::write_owner_only_file(&path, &current)?;
        }
        Ok(())
    }

    /// Removes the directories of workers this environment no longer runs.
    ///
    /// One directory per session, and the session is the only thing that can say whether it is
    /// still wanted. A launch that failed after its directory was made, a removal a platform
    /// refused while the worker was exiting, and a daemon that died between the two all leave one
    /// behind; this is where they go.
    ///
    /// # Errors
    ///
    /// Returns an error when the registry cannot be read.
    pub(super) async fn sweep_worker_dirs(&self) -> Result<()> {
        let live = {
            let registry = self.registry.lock().await;
            let mut live: std::collections::BTreeSet<SessionId> = registry
                .workers()?
                .into_iter()
                .map(|worker| worker.session_id)
                .collect();
            // Every phase in which something may still be running, or may still be resolved. A
            // reservation that has not been settled keeps its directory.
            for phase in [
                LaunchPhase::Reserved,
                LaunchPhase::Spawned,
                LaunchPhase::Claimed,
                LaunchPhase::Live,
                LaunchPhase::Fenced,
            ] {
                live.extend(
                    registry
                        .reservations_in(phase)?
                        .into_iter()
                        .map(|reservation| reservation.session_id),
                );
            }
            live
        };
        let Ok(entries) = std::fs::read_dir(self.paths.workers_dir()) else {
            return Ok(());
        };
        for entry in entries.flatten() {
            // The name is the session the directory belongs to. Anything else under here was not
            // put there by this daemon, and this daemon does not remove what it did not write.
            let Some(session_id) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<SessionId>().ok())
            else {
                continue;
            };
            if !live.contains(&session_id) {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
        Ok(())
    }

    /// Removes the job of every worker this environment defined one for that has ended.
    ///
    /// A daemon that was not running when a worker ended, or that stopped before that worker's job
    /// was removed, leaves the job loaded, and nothing else would ever remove it. So every job this
    /// environment still has defined is looked at when the daemon starts: one whose process has
    /// ended goes, and one whose process is still running is a live session's and is left exactly
    /// as it is. It is finished before the daemon serves anything, which is what keeps a job that
    /// a create of this daemon has defined and not yet started off the list. launchd is asked
    /// about each job in a few milliseconds. A look that reaches every job leaves defined only the
    /// jobs of workers that are still running and those whose removal launchd did not confirm; one
    /// that [`JOB_SWEEP_BOUND`] cuts short leaves the jobs it did not reach for the next start.
    async fn retire_ended_jobs(&self) {
        let jobs = self.paths.jobs_dir();
        let _ = tokio::task::spawn_blocking(move || {
            let deadline = std::time::Instant::now() + JOB_SWEEP_BOUND;
            let defined = crate::supervision::defined_worker_jobs(&jobs);
            for (looked, reservation_id) in defined.iter().enumerate() {
                if std::time::Instant::now() >= deadline {
                    eprintln!(
                        "kr-controller: {} of {} worker jobs were not looked at within \
                         {JOB_SWEEP_BOUND:?}; the next start looks at them again",
                        defined.len() - looked,
                        defined.len()
                    );
                    return;
                }
                if let JobRetirement::Unsettled(detail) =
                    crate::supervision::retire_worker_job(&jobs, *reservation_id)
                {
                    eprintln!(
                        "kr-controller: the job of the worker started for reservation \
                         {reservation_id} could not be removed: {detail}"
                    );
                }
            }
        })
        .await;
    }
}

/// What the directory and the registry show of the sessions, and what the registry shows of the
/// launches the record follows.
struct SessionsSeen {
    /// The sessions whose workers the directory verified.
    live: Vec<SessionId>,
    /// The sessions the registry records a worker for, or `None` when it cannot be read: a
    /// registry that cannot be read says nothing about which workers have ended, so nothing is
    /// taken for ended on that reading.
    recorded: Option<Vec<SessionId>>,
    /// The launches the registry shows to be over.
    launches: Launches,
    /// The privacy record.
    privacy: Arc<crate::privacy::EnvironmentPrivacy>,
}

impl SessionsSeen {
    /// Brings the record's view of the sessions into line with what was seen. An obligation that
    /// could not be written is held and written again by the tick. A launch that never produced a
    /// worker owes nothing; a delete the record refuses leaves it owed, and the next pass tries it
    /// again. Does nothing when the registry could not be read.
    fn record(&self, now_ms: kr_protocol::scalars::TimestampMs) {
        if let Some(recorded) = &self.recorded {
            let _ = self
                .privacy
                .sessions_seen(&self.live, recorded, &self.launches.ended, now_ms);
            let _ = self
                .privacy
                .discharge_unstarted(&self.launches.never_started);
        }
    }
}

/// Reads what the directory and the registry show of the sessions, or `None` once the daemon has
/// gone.
async fn see_the_sessions(daemon: &std::sync::Weak<Controller>) -> Option<SessionsSeen> {
    let (live, recorded, privacy) = {
        let controller = daemon.upgrade()?;
        let live: Vec<SessionId> = controller
            .directory
            .lock()
            .await
            .iter()
            .map(|worker| worker.descriptor.session_id)
            .collect();
        let recorded: Option<Vec<SessionId>> =
            controller
                .registry
                .lock()
                .await
                .workers()
                .ok()
                .map(|workers| {
                    workers
                        .into_iter()
                        .map(|worker| worker.session_id)
                        .collect()
                });
        (live, recorded, Arc::clone(&controller.privacy))
    };
    // A session that is neither running nor recorded is not thereby one that has ended: its worker
    // may not have reported yet. The registry, with the creates the daemon is running and the
    // kernel's answer about a launcher, says whether its launch is over, and whether a worker was
    // ever given a launch specification.
    let launches = match &recorded {
        Some(recorded) => {
            let unreached = {
                let privacy = Arc::clone(&privacy);
                let (live, recorded) = (live.clone(), recorded.clone());
                tokio::task::spawn_blocking(move || privacy.unreached(&live, &recorded))
                    .await
                    .unwrap_or_default()
            };
            let controller = daemon.upgrade()?;
            launches_over(&controller, &unreached).await
        }
        None => Launches::default(),
    };
    Some(SessionsSeen {
        live,
        recorded,
        launches,
        privacy,
    })
}

impl Controller {
    /// Brings the record's view of the sessions up to date, outside the tick's schedule, and
    /// tells no worker anything: a change to privacy mode asks for this before it lists the
    /// sessions it obliges, while the record has not been kept current by the tick. Done on a
    /// blocking thread, as every use of the record's lock is.
    pub(crate) async fn see_the_sessions_now(self: &Arc<Self>) {
        let privacy = Arc::clone(&self.privacy);
        let dormant = tokio::task::spawn_blocking(move || privacy.is_dormant())
            .await
            .unwrap_or(false);
        if !dormant {
            return;
        }
        let Some(seen) = see_the_sessions(&Arc::downgrade(self)).await else {
            return;
        };
        let now_ms = kr_ipc::now_ms();
        let _ = tokio::task::spawn_blocking(move || seen.record(now_ms)).await;
    }
}

impl Controller {
    /// Has the archive remove what the ended workers of the sessions privacy mode owes retained.
    ///
    /// A live session's worker records the privacy state and removes its own retained output and
    /// receipts when it is told privacy mode is on. A session whose worker has ended has nobody to
    /// tell, and what it kept is on the disk until something removes it, so the archive takes the
    /// session's recovery ownership and records the state and does the removals itself, one
    /// session after another. A session whose stores are held by another recovery, or that a
    /// worker may still own, is left for the next pass; a removal that left something is owed with
    /// the reason and tried again on a schedule. Only a removal that left nothing ends the
    /// session's obligation.
    ///
    /// The removal holds the daemon weakly while it waits, for its turn behind another removal or
    /// for a blocking thread, as the transfer sweep does: a daemon let go meanwhile goes at once,
    /// and a removal whose turn comes after that does nothing, leaving what it owed on the record
    /// for the next daemon. A removal holds the daemon only while it runs, and answers `None`
    /// when the daemon had gone before it began.
    pub(crate) async fn remove_closed_content(daemon: &std::sync::Weak<Self>) -> Option<()> {
        let (turn, privacy) = {
            let controller = daemon.upgrade()?;
            (
                Arc::clone(&controller.removing_closed),
                Arc::clone(&controller.privacy),
            )
        };
        let _alone = turn.lock_owned().await;
        let now_ms = kr_ipc::now_ms();
        let due = tokio::task::spawn_blocking(move || privacy.awaiting_removal(now_ms))
            .await
            .unwrap_or_default();
        for session_id in due {
            let daemon = std::sync::Weak::clone(daemon);
            let _ = tokio::task::spawn_blocking(move || {
                if let Some(controller) = daemon.upgrade() {
                    controller.remove_one_closed(session_id);
                }
            })
            .await;
        }
        Some(())
    }

    /// Brings the record up to date with the sessions that have ended and has the archive remove
    /// what they retained, outside the tick's schedule, so that a change to privacy mode answers
    /// with the removal done when it can be.
    pub(crate) async fn settle_closed_sessions(self: &Arc<Self>) {
        if let Some(seen) = see_the_sessions(&Arc::downgrade(self)).await {
            let now_ms = kr_ipc::now_ms();
            let _ = tokio::task::spawn_blocking(move || seen.record(now_ms)).await;
        }
        let _ = Self::remove_closed_content(&Arc::downgrade(self)).await;
    }

    /// Removes what one ended worker retained, under the recovery ownership of its session.
    fn remove_one_closed(&self, session_id: SessionId) {
        let archive = self.archive();
        let now_ms = kr_ipc::now_ms();
        let refused = |reason: String| {
            self.privacy
                .note_removal_refused(session_id, reason, now_ms)
        };
        let ownership = match archive.own_closed(session_id, || {
            self.collectable(session_id).map(|collectable| !collectable)
        }) {
            Ok(ownership) => ownership,
            // Another recovery holds the stores, or a worker may remain: the removal did not run,
            // and the report says why until a later pass has run it.
            Err(error) => {
                refused(error.to_string());
                return;
            }
        };
        // The state in force when the removal begins: the journal is told the generation a worker
        // of the session would hold now.
        match archive.remove_retained_content(&ownership, self.privacy.state().now()) {
            Ok(removed) if removed.is_complete() => {
                if let Err(error) = self.privacy.note_removed(session_id) {
                    refused(format!(
                        "its content is removed, and its obligation could not be ended: {error}"
                    ));
                }
            }
            Ok(removed) => refused(removed.left_behind.join("; ")),
            Err(error) => refused(error.to_string()),
        }
    }
}

/// One pass of privacy mode's tick, or `None` once the daemon has gone.
///
/// The record learns which workers are running and which have ended, retries what it owes, and
/// each worker whose session has not answered for the generation in force is told it, one after
/// another, and its answer recorded.
///
/// Answers whether the record then needs nothing of the tick until it says otherwise: it is
/// dormant and every session it follows is one the directory or the registry still shows or
/// the record has let go of.
async fn privacy_pass(daemon: &std::sync::Weak<Controller>) -> Option<bool> {
    let seen = see_the_sessions(daemon).await?;
    let now_ms = kr_ipc::now_ms();
    let privacy = Arc::clone(&seen.privacy);
    // The record learns which workers have ended before the archive is asked to settle them.
    let Ok(seen) = tokio::task::spawn_blocking(move || {
        seen.record(now_ms);
        seen
    })
    .await
    else {
        // The record's pass stopped before it could say what it learned. The daemon is still here,
        // so the tick goes on and the next pass learns it again.
        return Some(false);
    };
    Controller::remove_closed_content(daemon).await?;
    let (notices, dormant) = tokio::task::spawn_blocking(move || {
        let _ = seen.privacy.tick(now_ms);
        let notices = seen.privacy.notices_due(now_ms);
        // Dormant only when the registry could be read, so that what the pass has just learned of
        // the sessions is what it was told.
        let dormant = seen.recorded.as_ref().is_some_and(|recorded| {
            seen.privacy.is_dormant() && seen.privacy.unreached(&seen.live, recorded).is_empty()
        });
        (notices, dormant)
    })
    .await
    .unwrap_or_default();
    for notice in notices {
        let Some(ack) = tell_privacy(daemon, notice).await? else {
            continue;
        };
        let privacy = Arc::clone(&privacy);
        let _ = tokio::task::spawn_blocking(move || privacy.note_answer(&ack)).await;
    }
    Some(dormant)
}

/// Waits for the next pass of privacy mode's tick: for the record to say it has changed while it
/// needs nothing of the tick, and for the next tick otherwise.
async fn wait_for_the_next_pass(
    dormant: bool,
    changed: &tokio::sync::Notify,
    ticks: &mut tokio::time::Interval,
) {
    if dormant {
        changed.notified().await;
        // The pass this wake begins is the one the tick would have made at its next period, and
        // the period starts again from it.
        ticks.reset();
    } else {
        ticks.tick().await;
    }
}

/// What the registry shows of the launches of the sessions privacy mode's record has no worker for.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Launches {
    /// The sessions whose launch is over after a worker had claimed its reservation, or which the
    /// registry holds no reservation for: a worker ran, or may have, so what it retained is the
    /// archive's.
    pub(super) ended: Vec<SessionId>,
    /// The sessions whose launch can never hand out a launch specification: no worker ever claimed
    /// its reservation, and none can any more. No shell ran, so nothing was retained.
    pub(super) never_started: Vec<SessionId>,
}

/// The sessions among `unreached` whose launch the registry shows to be over, and those whose
/// launch never produced a worker.
///
/// A reservation in any phase before that, reserved, spawned, claimed, live or fenced after a
/// claim, is a worker that may be starting or running and that this host has not reached, so its
/// session is not over. Neither is a launch that is merely slow: one whose worker has not claimed
/// its reservation yet.
///
/// A launch never started when its reservation records no claim and cannot get one. A claim, which
/// is what hands a worker its launch specification, needs a reservation that is spawned, a launcher
/// identity recorded for it, and the launcher's own process on the other end. So a reservation that
/// failed or was fenced before a claim never will get one, nor will one that is spawned with a
/// launcher that has since ended, nor one that is spawned and recorded no launcher when the create
/// that spawned it has stopped waiting: only the create records a launcher, and a claim is refused
/// where no create is waiting for it. The registry is read once to find the launches that might
/// qualify, the launchers are asked about and the creates in progress are listed, and the registry
/// is read again under its guard before one is believed: a claim that committed in between is one
/// a worker ran from. A registry that cannot be read says nothing about any of them, and none is
/// over.
pub(super) async fn launches_over(controller: &Controller, unreached: &[SessionId]) -> Launches {
    launches_between(controller, unreached, async {}).await
}

/// [`launches_over`], with `between` run after the launchers have been asked about and before the
/// registry is read again. The daemon passes nothing; a test passes the claim it wants to commit
/// there.
pub(super) async fn launches_between(
    controller: &Controller,
    unreached: &[SessionId],
    between: impl std::future::Future<Output = ()>,
) -> Launches {
    if unreached.is_empty() {
        return Launches::default();
    }
    let mut launches = Launches::default();
    // Launches whose launcher might have ended without ever claiming, with the launcher, and
    // launches that recorded no launcher at all, with the reservation a create would be pending
    // under.
    let mut launchers = Vec::new();
    let mut unlaunched = Vec::new();
    {
        let registry = controller.registry.lock().await;
        for session_id in unreached {
            match registry.reservation_for_session(*session_id) {
                Ok(None) => launches.ended.push(*session_id),
                Ok(Some(reservation)) => match (reservation.phase, &reservation.claimed_key) {
                    (LaunchPhase::Closed, _) => launches.ended.push(*session_id),
                    (LaunchPhase::Failed, Some(_)) => launches.ended.push(*session_id),
                    (LaunchPhase::Failed | LaunchPhase::Fenced, None) => {
                        launches.never_started.push(*session_id);
                    }
                    (LaunchPhase::Spawned, None) => match reservation.launcher_identity {
                        Some(launcher) => launchers.push((*session_id, launcher)),
                        None => unlaunched.push((*session_id, reservation.reservation_id)),
                    },
                    _ => {}
                },
                Err(_) => return Launches::default(),
            }
        }
    }
    let mut ended_launchers = Vec::new();
    for (session_id, launcher) in launchers {
        let process = launcher.clone();
        let state = tokio::task::spawn_blocking(move || kr_ipc::identity::process_state(&process))
            .await
            .unwrap_or(kr_ipc::identity::ProcessState::Unknown {
                detail: "the question about the launcher did not finish".to_owned(),
            });
        if state == kr_ipc::identity::ProcessState::Ended {
            ended_launchers.push(session_id);
        }
    }
    // A create that is still waiting for its worker has an entry here, and a spawned reservation
    // it holds is not one that recorded no launcher for good: it may yet record one. A create that
    // has stopped waiting is refused every claim, and a claim takes the creator's variables only
    // after it has seen a recorded launcher, and only while the entry exists. So where the entry
    // was gone when the creates were listed and no launcher is recorded when the registry is read
    // again, no claim can have taken them, and the create, which ends its wait before it records a
    // launcher, can give them to none.
    let creating: std::collections::BTreeSet<_> =
        controller.pending.lock().await.keys().copied().collect();
    let create_ended: Vec<SessionId> = unlaunched
        .into_iter()
        .filter(|(_, reservation_id)| !creating.contains(reservation_id))
        .map(|(session_id, _)| session_id)
        .collect();
    between.await;
    if !ended_launchers.is_empty() {
        launches
            .never_started
            .extend(still_unclaimed(controller, &ended_launchers, true).await);
    }
    if !create_ended.is_empty() {
        launches
            .never_started
            .extend(still_unclaimed(controller, &create_ended, false).await);
    }
    launches
}

/// The sessions among `sessions` whose reservation is still spawned and unclaimed, and whose
/// launcher is recorded exactly when `launcher_recorded` says so, read now under the registry's
/// guard.
///
/// A claim takes the same guard and moves the reservation out of `spawned`, so a reservation found
/// here has not been claimed at this moment. One claimed since the caller last looked, one that
/// recorded a launcher since, and one the registry cannot be read for are not among them: a worker
/// may have run, or may yet. Where a launcher is recorded, a claim that commits after this read
/// was admitted for a process that has since ended, and gives a shell to nobody. Where none is,
/// no claim can be accepted at all: it needs a recorded launcher and the creator's variables.
pub(super) async fn still_unclaimed(
    controller: &Controller,
    sessions: &[SessionId],
    launcher_recorded: bool,
) -> Vec<SessionId> {
    let registry = controller.registry.lock().await;
    sessions
        .iter()
        .copied()
        .filter(|session_id| {
            matches!(
                registry.reservation_for_session(*session_id),
                Ok(Some(reservation))
                    if reservation.phase == LaunchPhase::Spawned
                        && reservation.claimed_key.is_none()
                        && reservation.launcher_identity.is_some() == launcher_recorded
            )
        })
        .collect()
}

/// Tells one worker the environment's privacy generation, and returns its answer; `None` once the
/// daemon has gone.
///
/// The daemon is held only while the worker's connection is reached, which is bounded, and the
/// exchange runs over that connection alone. A worker that cannot be reached, or does not answer in
/// time, answers nothing here and is told again on its schedule; its connection is retired when an
/// exchange on it failed part way, because nothing knows where its stream stands.
pub(super) async fn tell_privacy(
    daemon: &std::sync::Weak<Controller>,
    notice: crate::privacy::Notice,
) -> Option<Option<kr_protocol::privacy::PrivacyGenerationAck>> {
    let session_id = notice.session_id;
    let (reached, environment_id) = {
        let controller = daemon.upgrade()?;
        let reached = tokio::time::timeout(
            super::WORKER_EXCHANGE,
            controller.worker_client_of(session_id),
        )
        .await;
        (reached, controller.paths.environment_id())
    };
    let Ok(Ok(mut link)) = reached else {
        return Some(None);
    };
    let told = tokio::time::timeout(
        PRIVACY_EXCHANGE,
        link.client()
            .announce_privacy(kr_protocol::privacy::PrivacyGenerationNotice {
                environment_id,
                generation: kr_protocol::scalars::U64::new(notice.generation.get()),
                enabled: notice.enabled,
            }),
    )
    .await;
    match told {
        // An answer is about the session it names, and this connection is that session's alone.
        Ok(Ok(ack)) => {
            link.give_back();
            Some((ack.session_id == session_id).then_some(ack))
        }
        // The link is closed and the path given up, before the slot is released, as it goes out
        // of scope.
        Ok(Err(_)) | Err(_) => Some(None),
    }
}

/// What a controller needs before it starts.
pub struct ControllerSetup {
    /// The environment's directories.
    pub paths: EnvironmentPaths,
    /// The environment identity.
    pub environment_id: EnvironmentId,
    /// Opens or creates the persistent identity this daemon signs generation tokens with.
    ///
    /// It is a closure because it must run **after** the singleton lock is held: creating the
    /// environment's key is a first-start step, and two daemons racing for it would leave one of
    /// them holding a key no live worker recognises.
    pub identity: Box<dyn FnOnce() -> Result<ControllerIdentity> + Send>,
    /// Which store this daemon keeps its keys in.
    ///
    /// The closure above opens it for the identity; this is the same choice, for everything else
    /// this daemon keeps a key in. The store it opens for the daemon's device keys is the one the
    /// network's keys are kept in as well: one state directory has one store.
    pub secret_store: kr_crypto::store::StoreSelection,
    /// The boot this host is running.
    pub boot_identity: BootIdentity,
    /// How workers are started.
    pub supervisor: Box<dyn WorkerSupervisor>,
    /// The worker executable.
    pub worker_program: PathBuf,
    /// This daemon's build.
    pub build_id: BuildId,
    /// The release string sessions report as their terminal program version.
    pub release: String,
    /// Where the qualified shell packages are installed.
    ///
    /// `None` is the installation's own directory, or whatever
    /// [`PACKAGE_ROOT_VARIABLE`](kr_shell_integration::host::package::PACKAGE_ROOT_VARIABLE)
    /// names. A host that keeps its packages somewhere else is told, rather than being expected to
    /// arrange a variable for every process that needs to know.
    pub shell_packages: Option<PathBuf>,
    /// How a `terminal` presentation opens its window.
    ///
    /// This daemon is the only party on the host that can open one for a session created from
    /// somewhere else, so the presentation is its work. A host that opens nothing says so with
    /// [`NoTerminal`](crate::supervision::NoTerminal).
    pub terminal: Box<dyn crate::supervision::TerminalPresenter>,
}

/// Resolves the qualified package a create request selects, against one package root.
///
/// Section 7: an unqualified system shell may be a child application or an explicitly selected
/// `native_compat` top-level shell; it cannot claim the managed contract. The refusal names the
/// shell rather than substituting another, and at admission it happens before a reservation is
/// recorded, so an unsupported request costs the caller an error rather than a session that closes
/// itself.
///
/// Free of the controller on purpose: it reads the filesystem, so it runs on a thread that may
/// block rather than on the runtime this daemon serves its clients on.
///
/// # Errors
///
/// Returns [`ControllerError::ShellIntegrationUnsupported`] naming the shell, never a substitution.
/// Opens, adopts or creates this environment's clock floor for the boot, and says whether the
/// boot's clock continuity is lost.
///
/// Three cases, told apart by the file and by the registry's record of the floors created in
/// this boot:
///
/// 1. A file of this environment and boot that passes every check, whose identity is not recorded
///    as lost: opened as it stands, never truncated or replaced, so every worker that outlived a
///    daemon restart keeps mapping the same word. An identity the registry does not know (a start
///    that stopped between publishing the file and recording it) is recorded now.
/// 2. No usable file and no floor recorded for this boot: the boot's first start. A new floor is
///    created under a fresh identity and recorded as the boot's floor in force.
/// 3. No usable file and a floor recorded for this boot: the floor was lost, and a worker of this
///    boot may still map it. The boot's clock continuity is recorded as lost first, then a new
///    floor is created and recorded in force. A reading published only in the lost floor may have
///    passed a deadline nothing on record shows as passed, so until the owner establishes the
///    clock no bound that can pass is decided ([`crate::grants::policy::UtcFloor::bound`]).
///
/// A file of another boot, one that fails a check, and one whose identity is recorded as lost
/// count as no usable file and are replaced: a lost floor moved back into place is never adopted.
/// A new floor's first value is `durable_ms`, the floor this host last wrote down.
fn open_utc_floor(
    registry: &mut Registry,
    paths: &EnvironmentPaths,
    environment_id: EnvironmentId,
    boot_epoch: BootEpoch,
    durable_ms: u64,
) -> Result<(Arc<kr_ipc::floor::SharedFloor>, bool)> {
    use kr_ipc::floor::SharedFloor;

    registry.forget_other_boots(boot_epoch)?;
    let recorded = registry.floors_of_boot(boot_epoch)?;
    let path = paths.utc_floor_file();
    let adopted = SharedFloor::open(&path, environment_id, boot_epoch)
        .ok()
        .filter(|floor| {
            let identity = floor.identity();
            !recorded
                .iter()
                .any(|known| Some(known.identity) == identity && !known.in_force)
        });
    let floor = match adopted {
        Some(floor) => {
            if let Some(identity) = floor.identity()
                && !recorded.iter().any(|known| known.identity == identity)
            {
                registry.record_floor_in_force(boot_epoch, identity, kr_ipc::now_ms())?;
            }
            floor
        }
        None => {
            if !recorded.is_empty() {
                registry.lose_clock_continuity(boot_epoch, kr_ipc::now_ms())?;
            }
            let floor = SharedFloor::create(&path, environment_id, boot_epoch, durable_ms)?;
            let identity =
                floor
                    .identity()
                    .ok_or_else(|| ControllerError::RegistryUnavailable {
                        detail: "a clock floor created from a file has no identity".to_owned(),
                    })?;
            registry.record_floor_in_force(boot_epoch, identity, kr_ipc::now_ms())?;
            floor
        }
    };
    let lost = registry.clock_continuity_lost(boot_epoch)?;
    Ok((Arc::new(floor), lost))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// KR-REQ-22.10: a daemon starts the description process under the operating system's own
    /// memory limit, so that the ceiling is held by the system as well as by the daemon's reading,
    /// where the platform has such a limit.
    #[test]
    fn the_description_process_is_started_under_the_systems_memory_limit() {
        let launch = description_launch(
            PathBuf::from("kr-describe-inference"),
            Vec::new(),
            std::path::Path::new("runtime"),
            std::path::Path::new("state"),
        );
        assert!(launch.system_memory_limit);
    }

    /// KR-REQ-22.04: a daemon starts the description process of the installation's own folder, the
    /// one beside its worker program, in this environment's state directory and with this
    /// environment's runtime directory, and the files the daemon fetches for the process stay in a
    /// directory inside that state directory. The daemon of an installation inside a WSL2
    /// distribution is this daemon, so that installation runs its own process, as a Linux host
    /// does.
    ///
    /// The case builds the host's setup on a started controller and reads it, and reads the folder
    /// of the host that the start gave the same setup: it starts no description process and runs
    /// nothing inside a WSL2 distribution.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_description_process_is_the_installations_own_and_runs_in_this_environments_directories()
     {
        let temp = kr_ipc::testing::TempHost::create();
        let installation = temp.root().join("installation");
        let setup = ControllerSetup {
            worker_program: installation.join("kr-worker"),
            ..crate::service::a_floor_owed_its_record::setup(&temp)
        };
        let environment = temp.environment();
        let controller = crate::service::Controller::start(setup)
            .await
            .expect("the daemon starts");

        let built = controller.description_host_setup(controller.description_settings());

        assert_eq!(
            built.launch.program,
            installation.join("kr-describe-inference"),
            "the program is the installation's own, beside the worker"
        );
        assert_eq!(
            built.launch.arguments,
            [
                std::ffi::OsString::from("--runtime-dir"),
                environment.runtime_dir().as_os_str().to_owned()
            ],
            "the process is given this environment's runtime directory"
        );
        assert_eq!(built.launch.working_directory, environment.state_dir());
        assert!(
            built.launch.models.starts_with(environment.state_dir()),
            "the model directory is inside this environment's state directory: {:?}",
            built.launch.models
        );
        assert_ne!(built.launch.models, environment.state_dir());
        assert_eq!(built.state_dir, environment.state_dir());

        let host = controller
            .descriptions
            .host()
            .expect("the started daemon runs a description host");
        assert!(
            host.models().starts_with(environment.state_dir()),
            "the host keeps the files it fetches inside this environment's state directory: {:?}",
            host.models()
        );
        assert_ne!(host.models(), environment.state_dir());
    }

    /// While the record needs nothing of privacy mode's tick, the tick has no period
    /// of its own: it waits for the record to say it changed, however long that is, and begins a
    /// new period from the pass that wake makes. Otherwise it waits for its next period.
    #[tokio::test(start_paused = true)]
    async fn a_dormant_tick_waits_for_the_record_and_an_active_one_for_its_period() {
        let changed = tokio::sync::Notify::new();
        let mut ticks = tokio::time::interval(PRIVACY_TICK);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // The first period of an interval is at once.
        wait_for_the_next_pass(false, &changed, &mut ticks).await;

        assert!(
            tokio::time::timeout(
                Duration::from_secs(60 * 60),
                wait_for_the_next_pass(true, &changed, &mut ticks)
            )
            .await
            .is_err(),
            "a dormant tick waits an hour for nothing"
        );
        changed.notify_one();
        assert!(
            tokio::time::timeout(
                Duration::from_millis(1),
                wait_for_the_next_pass(true, &changed, &mut ticks)
            )
            .await
            .is_ok(),
            "and a change to the record ends its wait at once"
        );

        // The period started again from that pass: the next is a whole period away.
        assert!(
            tokio::time::timeout(
                PRIVACY_TICK - Duration::from_millis(1),
                wait_for_the_next_pass(false, &changed, &mut ticks)
            )
            .await
            .is_err(),
            "an active tick waits for its period"
        );
        assert!(
            tokio::time::timeout(
                Duration::from_millis(2),
                wait_for_the_next_pass(false, &changed, &mut ticks)
            )
            .await
            .is_ok(),
            "and makes its pass when the period has gone"
        );
    }
}
