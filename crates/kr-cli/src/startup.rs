//! `kr host startup`, and `kr new` starting this environment's control daemon when none runs.
//!
//! Section 7 lets `kr new` have the per-user controller started on demand only on a host that was
//! set up for it. A host that was not answers `HOST_NOT_CONFIGURED` with the setup action, and the
//! command installs no service, enables no lingering and obtains no privilege on the way. The setup
//! is the one selection `startup.controller` in this environment's configuration document, which
//! `kr host startup` writes as a validated edit with no daemon running and `kr doctor` reports. It
//! chooses one of two starts.
//!
//! The service start, `service`, is for a host whose per-user service manager should start the
//! daemon: `kr host startup --set service` also writes the manager's definition of the daemon and
//! records it, and `kr new` asks the manager to start it, as [`crate::service_manager`] describes.
//! `kr host startup` moving away from it removes exactly what it wrote, and no daemon is ended.
//!
//! The standalone start, `standalone`, is the standalone headless profile, for a host where no
//! service manager was set up to start the daemon. Under it, `kr new` runs the daemon installed
//! beside this command, `kr-controller`, detached from
//! the command: in a session and a process group of its own, with no controlling terminal and none
//! of the command's streams, working in the environment's own state directory and told the
//! environment's own runtime and state roots. It inherits the command's environment, `PATH`
//! included, exactly as a daemon started by hand from the same shell does. Everything else about
//! it is an ordinary start: it keeps its keys where an installed daemon keeps them, serves the
//! private endpoints it always serves, and takes the environment's singleton lock and advances its
//! generation, which is what leaves one daemon when several commands start one at once. The command
//! waits a bounded time for the daemon to answer and then goes on as it would against a daemon that
//! was already running.
//!
//! What such a daemon writes goes to `controller.log` in the environment's state directory, where
//! the service start's daemon writes too, and a daemon that does not answer in time is named in
//! the command's failure with the last line of that log. The command does not end it: a daemon still starting, such as one waiting on a person
//! to allow access to a credential store, may yet come up, and the singleton lock already keeps a
//! second one from serving beside it.
//!
//! A daemon that could not bind one of its endpoints writes one line of a fixed grammar to that log
//! and ends. When the last line since the start began is exactly that line, for an endpoint this
//! command computes for the same environment and written by the process it started, the wait stops
//! at once and the failure says why in this command's words, from the line's fields. Every other
//! end waits out the bound, so commands that start a daemon at once converge on the one that holds
//! the environment.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use kr_client::shown;
use kr_client::shown::Shown;
use kr_ipc::client::{Listed, LocalClient};
use kr_ipc::install::Permit;
use kr_ipc::listen::{ListenLine, ListenRefusal, ListenRole};
use kr_ipc::paths::{Endpoint, EnvironmentPaths, HostPaths};
use kr_protocol::hostinfo::configuration::{Change, ControllerStartup, DocumentState};
use kr_protocol::local::LocalClientKind;

use crate::cli::StartupArguments;
use crate::error::{CliError, Result};
use crate::host_stop::{Gave, Sight, gave_by_the_greeting};
use crate::resolve::{self, KnownEnvironment};
use crate::service_manager;

/// How long `kr new` waits for a daemon it started to answer on its endpoint.
pub const START_BOUND: Duration = Duration::from_secs(30);

/// How long one attempt to reach a daemon that is already listening is given to be answered.
pub const ANSWER_BOUND: Duration = Duration::from_secs(10);

/// How often the endpoint is tried while the command waits.
const RETRY: Duration = Duration::from_millis(50);

/// How often a wait for a daemon's answer asks whether the start should stop waiting.
const TICK: Duration = Duration::from_millis(200);

/// How long the last look for a daemon another command started is given, once a start stopped.
const LAST_LOOK: Duration = Duration::from_secs(1);

/// The words that end an instruction to try again.
const TRY_AGAIN: &str = "run the command again";

/// The file in an environment's state directory that a daemon the standalone start runs writes to.
pub const LOG_FILE: &str = "controller.log";

/// The largest the log may be when a start begins. A larger one is emptied first, because a log
/// nobody rotates must not grow for as long as the host is installed.
const LOG_LIMIT: u64 = 1024 * 1024;

/// The most of the log a failure reads back.
const LOG_TAIL: u64 = 4096;

/// What this environment's configuration document chooses about starting its control daemon.
#[derive(Clone, PartialEq, Eq)]
pub struct Chosen {
    /// The way of starting it, when the document chooses one.
    pub controller: Option<ControllerStartup>,
    /// Where the document is.
    pub document: PathBuf,
    /// What the document turned out to be.
    pub state: DocumentState,
    /// What was found, what the host does while it cannot use the document, and how to put it
    /// right, as the document's status says it.
    pub detail: kr_protocol::hostinfo::export::Sentence,
    /// The revision the document is at, or zero when there is none.
    pub revision: u64,
}

impl Chosen {
    /// Reads this environment's document.
    ///
    /// A document this build cannot use chooses nothing, and says why in `state`.
    #[must_use]
    pub fn read(paths: &EnvironmentPaths) -> Self {
        Self::read_at(&crate::doctor::configuration::document_path(paths))
    }

    /// Reads the document at `document`: where a daemon that was started with variables of its own
    /// reads it.
    #[must_use]
    pub fn read_at(document: &std::path::Path) -> Self {
        let loaded = crate::doctor::configuration::load_at(document);
        Self {
            controller: loaded
                .document
                .as_ref()
                .and_then(|document| document.startup.controller()),
            document: document.to_path_buf(),
            state: loaded.status.state,
            detail: loaded.status.detail.clone(),
            revision: loaded.revision(),
        }
    }

    /// Why the document chooses no start, for a command that must start a daemon.
    fn nothing_chosen(&self) -> Shown {
        if self.state.is_a_problem() {
            shown!(
                "this environment's configuration document, {}, cannot be used ({}), so it \
                 chooses no start for a control daemon: {}",
                Shown::root(&self.document),
                self.state.as_str(),
                Shown::sentence(&self.detail)
            )
        } else {
            Shown::said("this environment chooses no start for a control daemon")
        }
    }

    /// What a person does where no start is chosen and a command must start a daemon: the choices
    /// this platform has, or the start by hand.
    fn choose_or_start_by_hand(&self) -> Shown {
        if self.state.is_a_problem() {
            return Shown::said(
                "Put the document right and run kr host restart again, or run kr host stop and \
                 start kr-controller yourself.",
            );
        }
        if cfg!(unix) {
            Shown::said(
                "Choose one with kr host startup --set service or kr host startup --set \
                 standalone and run kr host restart again, or run kr host stop and start \
                 kr-controller yourself.",
            )
        } else {
            Shown::said(
                "Choose the standalone start with kr host startup --set standalone and run kr \
                 host restart again, or run kr host stop and start kr-controller yourself.",
            )
        }
    }

    /// What a person does about this environment when no daemon answers and none may be started.
    fn setup_action(&self) -> Shown {
        if self.state.is_a_problem() {
            shown!(
                "this environment's configuration document, {}, cannot be used ({}), so it \
                 chooses no way of starting a control daemon, and one started by hand creates no \
                 new session: {}",
                Shown::root(&self.document),
                self.state.as_str(),
                Shown::sentence(&self.detail)
            )
        } else {
            Shown::said(SETUP_ACTION)
        }
    }
}

/// What a person does about this installation's own environment when no daemon runs and nothing is
/// chosen: start one, or choose which of the two starts `kr new` uses.
#[cfg(unix)]
const SETUP_ACTION: &str = "start the control daemon, kr-controller, for it, or, for this \
                            installation's own environment, choose how kr new starts one: \
                            `kr host startup --set service` has this user's service manager \
                            start it, and `kr host startup --set standalone` starts it detached \
                            from the command";

/// What a person does about this installation's own environment when no daemon runs and nothing is
/// chosen: start one, or choose the standalone start, which is this platform's.
#[cfg(windows)]
const SETUP_ACTION: &str = "start the control daemon, kr-controller, for it, or, for this \
                            installation's own environment, choose how kr new starts one: `kr \
                            host startup --set standalone` has this user's scheduled task start it";

/// Runs `kr host startup`: shows what this environment chooses, or makes a choice as one validated
/// edit of its configuration document.
///
/// Choosing the service start writes the service manager's definition of the daemon first, records
/// it and has the manager take it; choosing anything else removes exactly what the service start
/// wrote. Nothing more changes. No daemon is asked, none is started or ended, and no privilege is
/// obtained; `kr new` reads the choice the next time it finds no daemon running.
///
/// # Errors
///
/// Returns [`CliError::Usage`] for a way of starting this build does not know, for an edit the
/// document refuses and for a definition kr may not replace, each with nothing changed, and what
/// failed otherwise.
pub fn run(paths: &HostPaths, arguments: &StartupArguments, json: bool) -> Result<()> {
    let environment = resolve::select(paths, None)?;
    let change = if arguments.clear {
        Some(None)
    } else {
        arguments
            .set
            .as_deref()
            .map(|value| {
                ControllerStartup::from_wire(value)
                    .map(Some)
                    .ok_or_else(|| {
                        CliError::Usage(shown!(
                            "the value given is not a way of starting the control daemon: \
                             choose {}",
                            Shown::joined(
                                ControllerStartup::ALL.map(|startup| Shown::said(startup.as_str())),
                                " or "
                            )
                        ))
                    })
            })
            .transpose()?
    };
    let changed = match change {
        Some(startup) => changed(&environment.paths, startup)?,
        None => Changed::default(),
    };
    let Changed {
        notes,
        removal,
        #[cfg(windows)]
            task: task_changed,
    } = changed;
    let chosen = Chosen::read(&environment.paths);
    let inspected = service_manager::inspect(
        &environment.paths,
        chosen.controller == Some(ControllerStartup::Service),
    );
    let (inspection, unestablished) = match inspected {
        Some(Ok(inspection)) => (Some(inspection), None),
        Some(Err(why)) => (None, Some(why)),
        None => (None, None),
    };
    #[cfg(windows)]
    let task_report = windows::report(
        &environment.paths,
        chosen.controller == Some(ControllerStartup::Standalone),
    );
    if json {
        let startup = crate::output::Document::new()
            .with(
                "controller",
                chosen.controller.map(ControllerStartup::as_str),
            )
            .with(
                "source",
                if chosen.controller.is_some() {
                    "host_configuration"
                } else {
                    "default"
                },
            )
            .with("document", Shown::root(&chosen.document))
            .with("document_state", chosen.state.as_str())
            .with("revision", crate::output::said(&chosen.revision))
            .with(
                "definition",
                inspection.as_ref().map(service_manager::Inspection::json),
            )
            .with("definition_unestablished", unestablished.clone());
        #[cfg(windows)]
        let startup = match &task_report {
            Some(report) => startup.with("task", report.json()),
            None => startup,
        };
        let mut document = crate::output::Document::new().with("ok", true).with(
            "environment_id",
            crate::output::said(&environment.environment_id),
        );
        #[cfg(windows)]
        if let Some(changed) = &task_changed {
            document.set("task_change", changed.json());
        }
        // What the service start removed and left are files kr derived and recorded writing, said
        // whole as every path this program derives is.
        if !removal.removed.is_empty() || !removal.left.is_empty() {
            document.set(
                "removed",
                removal
                    .removed
                    .iter()
                    .map(|path| Shown::root(path))
                    .collect::<Vec<_>>(),
            );
            document.set(
                "left",
                removal
                    .left
                    .iter()
                    .map(|(path, why)| {
                        crate::output::Document::new()
                            .with("path", Shown::root(path))
                            .with("why", why.clone())
                    })
                    .collect::<Vec<_>>(),
            );
        }
        if !notes.is_empty() {
            document.set("notes", notes);
        }
        crate::output::document(&document.with("startup", startup));
    } else {
        crate::output::say(&describe(&chosen, inspection.as_ref()));
        #[cfg(windows)]
        {
            if let Some(changed) = &task_changed {
                crate::output::say(&changed.describe(environment.environment_id));
            }
            if let Some(report) = &task_report {
                crate::output::say(&report.describe());
            }
        }
        if let Some(why) = &unestablished {
            crate::output::say(&shown!(
                "what the service start has for this environment cannot be established: {}",
                why.clone()
            ));
        }
        for path in &removal.removed {
            crate::output::say(&shown!("removed {}", Shown::root(path)));
        }
        for (path, why) in &removal.left {
            crate::output::say(&shown!("left {}: {}", Shown::root(path), why.clone()));
        }
        crate::output::lines(&notes);
    }
    Ok(())
}

/// What `kr host startup` changed.
#[derive(Default)]
struct Changed {
    /// What a person should know about what the service manager holds.
    notes: Vec<crate::output::Line>,
    /// What removing the service start's definition did.
    removal: service_manager::Removal,
    /// What happened to the environment's scheduled task.
    #[cfg(windows)]
    task: Option<windows::TaskChanged>,
}

/// Makes `startup` this environment's choice, as one validated edit of its configuration
/// document, with what each start keeps outside the document brought in line first.
fn changed(environment: &EnvironmentPaths, startup: Option<ControllerStartup>) -> Result<Changed> {
    #[cfg(windows)]
    if startup == Some(ControllerStartup::Service) {
        return Err(CliError::Usage(Shown::said(
            "the service start is not set up on this platform, where the standalone start is: \
             kr host startup --set standalone has this user's scheduled task start the control \
             daemon",
        )));
    }
    // The writers' lock before anything else, and the permit for each record this change writes
    // before any is: a release `current` names that reads either at another version than this kr
    // writes it refuses the change with the definition, the record and the document as they were.
    let writers = crate::barrier::hold_for_configuration(environment)?;
    let configuration = crate::barrier::permit(&writers, &crate::doctor::configuration::WRITTEN)?;
    #[cfg(unix)]
    let service = (startup == Some(ControllerStartup::Service))
        .then(|| crate::barrier::permit(&writers, &service_manager::WRITTEN))
        .transpose()?;
    let change = Change::ControllerStartup(startup);
    // Refused before anything else is touched, so a document this build must not rewrite
    // leaves the service manager's definition as it was too.
    crate::doctor::configuration::validate(environment, &change)?;
    // A first use of the environment, on a host where no daemon has run yet, as an edit of
    // its document is: the record and the lock live in its state directory.
    environment.create()?;
    // One change at a time, from the definition to the document: held until the document is
    // written, so no other change or start request sees one without the other. The document's
    // own lock is taken inside, after this one, as everywhere.
    let held = service_manager::lock(environment)?;
    #[cfg(unix)]
    let changed = changed_under(
        environment,
        &change,
        &held,
        (&configuration, service.as_ref()),
    )?;
    #[cfg(windows)]
    let changed = changed_under(environment, startup, &change, &held, &configuration)?;
    drop(held);
    Ok(changed)
}

/// Brings the service manager's definition in line with the choice, then writes the document.
///
/// `permits` are the leave to write the document, and the leave to write the service record, which
/// is asked for when, and only when, the service start is chosen: with it the definition is
/// written, and without it what the service start wrote is removed.
#[cfg(unix)]
fn changed_under(
    environment: &EnvironmentPaths,
    change: &Change,
    held: &service_manager::Lock,
    permits: (&Permit<'_>, Option<&Permit<'_>>),
) -> Result<Changed> {
    let (configuration, service) = permits;
    let mut changed = Changed::default();
    if let Some(service) = service {
        changed.notes = service_manager::install(environment, held, service)?.notes;
    } else {
        changed.removal = service_manager::remove(environment, held)?;
        changed.notes.append(&mut changed.removal.notes);
    }
    crate::doctor::configuration::apply(environment, change, configuration)?;
    Ok(changed)
}

/// Brings the environment's scheduled task in line with `startup`, then writes the document, and
/// puts the task back as it was when the document is not written.
#[cfg(windows)]
fn changed_under(
    environment: &EnvironmentPaths,
    startup: Option<ControllerStartup>,
    change: &Change,
    _held: &service_manager::Lock,
    configuration: &Permit<'_>,
) -> Result<Changed> {
    Ok(Changed {
        task: Some(windows::change(
            environment,
            startup,
            change,
            configuration,
        )?),
        ..Changed::default()
    })
}

/// What `kr host startup` tells a person: the document the choice is in, whose path this command
/// derived itself and says whole, as its failures do.
fn describe(chosen: &Chosen, inspection: Option<&service_manager::Inspection>) -> Shown {
    let left_over = |text: Shown| match inspection {
        Some(inspection) if inspection.recorded => shown!(
            "{}\na service definition kr wrote is still installed, and nothing uses it: {}; kr \
             host startup --clear removes it",
            text,
            inspection.describe()
        ),
        _ => text,
    };
    let document = Shown::root(&chosen.document);
    match chosen.controller {
        Some(ControllerStartup::Service) => shown!(
            "startup: service, from {} at revision {}: kr new asks this user's service manager to \
             start this environment's control daemon when none is running{}",
            document,
            chosen.revision,
            inspection.map_or_else(
                || Shown::said(""),
                |inspection| shown!("; {}", inspection.describe())
            )
        ),
        Some(ControllerStartup::Standalone) => left_over(shown!(
            "startup: standalone, from {} at revision {}: {}",
            document,
            chosen.revision,
            STANDALONE_SAID
        )),
        None if chosen.state.is_a_problem() => left_over(shown!(
            "startup: none, because the configuration document {} is {}: kr new starts no \
             control daemon",
            document,
            chosen.state.as_str()
        )),
        None => left_over(Shown::said(NOTHING_CHOSEN)),
    }
}

/// What the standalone start does, as `kr host startup` says it.
#[cfg(unix)]
const STANDALONE_SAID: &str =
    "kr new starts this environment's control daemon itself when none is running";

/// What the standalone start does, as `kr host startup` says it.
#[cfg(windows)]
const STANDALONE_SAID: &str = "kr new has this user's scheduled task for this environment start \
                               its control daemon when none is running";

/// What `kr host startup` says of an environment that chooses no start.
#[cfg(unix)]
const NOTHING_CHOSEN: &str = "startup: none: kr new starts no control daemon, and says what to set \
                              up when none is running; kr host startup --set service has this \
                              user's service manager start it, and kr host startup --set \
                              standalone chooses the standalone start";

/// What `kr host startup` says of an environment that chooses no start.
#[cfg(windows)]
const NOTHING_CHOSEN: &str = "startup: none: kr new starts no control daemon, and says what to set \
                              up when none is running; kr host startup --set standalone chooses \
                              the standalone start, in which this user's scheduled task starts it";

/// A daemon this command started, or had its service manager start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Started {
    /// Its process identifier, when it is known.
    pub pid: Option<u32>,
    /// The start that started it.
    pub start: ControllerStartup,
    /// The service manager asked, under the service start.
    pub manager: Option<service_manager::Manager>,
}

impl Started {
    /// What `kr new` tells a person it did, for the environment the daemon serves.
    #[must_use]
    pub fn describe(&self, environment: kr_protocol::ids::EnvironmentId) -> Shown {
        let process = self
            .pid
            .map_or_else(|| Shown::said(""), |pid| shown!(" (process {})", pid));
        match self.manager {
            Some(manager) => shown!(
                "{} started the control daemon for environment {}{} under the service start",
                manager.as_str(),
                environment,
                process
            ),
            None => shown!(
                "started the control daemon for environment {}{} under the {} start",
                environment,
                process,
                self.start.as_str()
            ),
        }
    }
}

/// How long each wait of the standalone start is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Bounds {
    /// One attempt to reach a daemon: the connection and the daemon's hello together. A daemon
    /// that accepts the connection and never says hello has not answered.
    answer: Duration,
    /// From the moment this command starts a daemon to the moment one answers.
    start: Duration,
}

/// The waits `kr new` uses.
const BOUNDS: Bounds = Bounds {
    answer: ANSWER_BOUND,
    start: START_BOUND,
};

/// Reaches the environment's control daemon for `kr new`, starting it first, or having the service
/// manager start it, where this environment chooses a start and none is running.
///
/// A daemon is started only when nothing listens on the environment's endpoint at all. One that is
/// there and answers badly, or does not answer, is reported as it is: starting another beside it
/// would be starting a daemon that cannot take the environment.
///
/// # Errors
///
/// Returns [`CliError::HostUnavailable`] with the setup action when no daemon answers and none may
/// be started, and [`CliError::Unfinished`] with `ENVIRONMENT_UNAVAILABLE` when a daemon that is
/// there did not answer within [`ANSWER_BOUND`] or one this command started did not answer within
/// [`START_BOUND`].
pub async fn open_or_start(
    paths: &HostPaths,
    environment: &KnownEnvironment,
) -> Result<(LocalClient, Option<Started>)> {
    let launched = Launching::default();
    open_or_start_within(paths, environment, BOUNDS, &launched, &unseen)
        .await
        .map_err(|error| launched.with_ask(error))
}

/// What a start made of its request, for a command that must tell a start that was never made from
/// one that was made and not answered.
#[derive(Default)]
pub(crate) struct Launching {
    /// The start that was made: the daemon this command started, or the start that the service
    /// manager or the scheduled task was asked to make, with no process number where the service
    /// manager's start command ran and failed or gave no answer. It is none until a daemon was
    /// started or a request was made, and stays none for a start command that was not run, and
    /// for a request that was withdrawn before any starter took it.
    made: Mutex<Option<Started>>,
    /// What a person can do after the start's failure, where the failure's sentence gives it
    /// apart: the failure ends with the full stop of the sentence that frames it, and this follows
    /// as a sentence of its own.
    ask: Mutex<Option<&'static str>>,
    /// The daemon that was asked for may still come up.
    pending: AtomicBool,
}

impl Launching {
    /// A daemon was started, or the manager or the task was asked to start one: `started` is the
    /// start that was made, and the daemon it asked for may still come up.
    pub(crate) fn start_made(&self, started: Started) {
        *self.made.lock().unwrap_or_else(PoisonError::into_inner) = Some(started);
        self.pending.store(true, Ordering::SeqCst);
    }

    /// The daemon that was asked for has ended and the manager starts it no more: a process this
    /// command started was seen to end, or the process that a service manager named wrote the
    /// log's refusal of a bind and ended with it, under a policy that the manager reported when it
    /// was asked, which holds no restart. The start was made, and no daemon it asked for may still
    /// come up.
    #[cfg(unix)]
    pub(crate) fn process_ended(&self) {
        self.pending.store(false, Ordering::SeqCst);
    }

    /// The request was withdrawn before any starter took it: no start was made, and no daemon may
    /// still come up for it.
    #[cfg(windows)]
    fn request_withdrawn(&self) {
        *self.made.lock().unwrap_or_else(PoisonError::into_inner) = None;
        self.pending.store(false, Ordering::SeqCst);
    }

    /// The start that was made, as the start or the request gave it: none where no daemon was
    /// started and none was asked for.
    pub(crate) fn made(&self) -> Option<Started> {
        *self.made.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the daemon that was asked for may still come up.
    pub(crate) fn may_still_start(&self) -> bool {
        self.pending.load(Ordering::SeqCst)
    }

    /// The failure's sentence gives its ask apart: it follows the sentence as a sentence of its own.
    #[cfg(unix)]
    fn ask_follows(&self, ask: &'static str) {
        *self.ask.lock().unwrap_or_else(PoisonError::into_inner) = Some(ask);
    }

    /// What a person can do after the start's failure, where the failure's sentence gives it apart.
    pub(crate) fn ask(&self) -> Option<&'static str> {
        *self.ask.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `error` as a command that prints it without a frame says it: where the start's failure gave
    /// its ask apart, the ask follows the failure's sentence as a sentence of its own.
    pub(crate) fn with_ask(&self, error: CliError) -> CliError {
        match (error, self.ask()) {
            (CliError::Unfinished { code, message }, Some(ask)) => CliError::Unfinished {
                code,
                message: shown!("{}. {}", message, ask),
            },
            (error, _) => error,
        }
    }
}

/// [`open_or_start`] for a command that must tell a start that was never made from one that was
/// made and not answered: `launched` says whether a daemon has been started, or the service manager
/// or the scheduled task has been asked to start one, and whether the daemon may still come up; it
/// says neither where the start failed before. Each attempt of the start to reach the daemon is told
/// to `seen` as it is made and ends.
///
/// # Errors
///
/// Returns what [`open_or_start`] returns.
pub(crate) async fn open_or_start_telling(
    paths: &HostPaths,
    environment: &KnownEnvironment,
    launched: &Launching,
    seen: Seen<'_>,
) -> Result<(LocalClient, Option<Started>)> {
    open_or_start_within(paths, environment, BOUNDS, launched, seen).await
}

async fn open_or_start_within(
    paths: &HostPaths,
    environment: &KnownEnvironment,
    bounds: Bounds,
    launched: &Launching,
    seen: Seen<'_>,
) -> Result<(LocalClient, Option<Started>)> {
    let endpoint = environment.paths.controller_endpoint()?;
    let error = match find(environment, &endpoint, bounds, &[]).await? {
        Found::Answering(client) => return Ok((ours(*client)?, None)),
        Found::Vacant(error) => error,
    };
    start_vacant(
        paths,
        environment,
        &endpoint,
        &error,
        bounds,
        launched,
        seen,
    )
    .await
}

/// The part of a start that follows the look, for `kr new` and `kr host restart` alike: nothing
/// listens at the endpoint, so the start this environment chooses is made.
async fn start_vacant(
    paths: &HostPaths,
    environment: &KnownEnvironment,
    endpoint: &kr_ipc::paths::Endpoint,
    error: &kr_ipc::IpcError,
    bounds: Bounds,
    launched: &Launching,
    seen: Seen<'_>,
) -> Result<(LocalClient, Option<Started>)> {
    // The daemon beside this command serves the environment its roots name as this installation's
    // own, and no other, so for any other environment there is nothing to choose here.
    let installation = paths.open_environment_id()?;
    if environment.environment_id != installation {
        return Err(resolve::not_running(
            &environment.paths,
            error,
            shown!(
                "start the control daemon, kr-controller, for it; the standalone start serves this \
                 installation's own environment, {}, and no other",
                installation
            ),
        ));
    }
    let chosen = Chosen::read(&environment.paths);
    match chosen.controller {
        Some(ControllerStartup::Standalone) => {
            standalone(paths, &environment.paths, endpoint, bounds, launched, seen).await
        }
        Some(ControllerStartup::Service) => {
            let (client, started) = managed(
                &environment.paths,
                endpoint,
                error,
                bounds,
                &[],
                (launched, seen),
            )
            .await?;
            Ok((ours(client)?, started))
        }
        None => Err(resolve::not_running(
            &environment.paths,
            error,
            chosen.setup_action(),
        )),
    }
}

/// A start that cannot be made, found before anything was stopped.
pub(crate) struct Unstartable {
    /// What is wrong, in the start's own words.
    pub(crate) why: Shown,
    /// What a person does about it, where the start's own words do not say.
    pub(crate) remedy: Option<Shown>,
    /// Whether the setup is wrong, which no retry mends, and not a manager or a lock that could not
    /// be asked.
    pub(crate) not_set_up: bool,
}

/// What this environment's start needs before it makes anything, which `kr host restart` finds out
/// before it stops anything: a start is chosen, and its program or its service definition is there.
/// It starts nothing and holds nothing when it returns. It makes the environment's directories and
/// the log file where they are not there, as a start does, and writes nothing into them.
///
/// # Errors
///
/// Returns why no start can follow a stop.
pub(crate) async fn preflight(
    environment: &KnownEnvironment,
) -> std::result::Result<ControllerStartup, Unstartable> {
    let chosen = Chosen::read(&environment.paths);
    let unusable = |error: CliError| Unstartable {
        why: kr_client::shown::Said::said(&error),
        remedy: None,
        not_set_up: true,
    };
    match chosen.controller {
        None => Err(Unstartable {
            why: chosen.nothing_chosen(),
            remedy: Some(chosen.choose_or_start_by_hand()),
            not_set_up: true,
        }),
        Some(ControllerStartup::Standalone) => {
            standalone_can_be_started(&environment.paths)
                .await
                .map_err(unusable)?;
            can_write_where_a_start_writes(&environment.paths).map_err(unusable)?;
            Ok(ControllerStartup::Standalone)
        }
        Some(ControllerStartup::Service) => {
            service_is_set_up(&environment.paths).await?;
            service_program_can_be_run().map_err(unusable)?;
            can_write_where_a_start_writes(&environment.paths).map_err(unusable)?;
            Ok(ControllerStartup::Service)
        }
    }
}

/// The directories and the log that every start makes and opens before it starts anything, as a
/// start does it but without emptying a log that has grown too large: a start finds them unusable
/// only after the stop.
fn can_write_where_a_start_writes(environment: &EnvironmentPaths) -> Result<()> {
    environment.create()?;
    Log::check(&environment.state_dir().join(LOG_FILE))
}

/// This user can run the program at `program`, which a start finds out only when it starts it.
#[cfg(unix)]
fn can_be_run(program: &std::path::Path) -> Result<()> {
    rustix::fs::access(program, rustix::fs::Access::EXEC_OK).map_err(|errno| {
        CliError::HostUnavailable(shown!(
            "the control daemon at {} cannot be run by this user: {}",
            Shown::root(program),
            Shown::io(&std::io::Error::from(errno))
        ))
    })
}

/// The standalone start has its program, and this user can run it. Held only for the look: the
/// start itself takes its own hold.
#[cfg(unix)]
async fn standalone_can_be_started(_environment: &EnvironmentPaths) -> Result<()> {
    let (program, _held) = standalone_program()?;
    can_be_run(&program)
}

/// The service start's program is there, and this user can run it: the manager runs the program
/// the definition names, which is the one this installation writes now.
#[cfg(unix)]
fn service_program_can_be_run() -> Result<()> {
    let program = daemon_program()?;
    if !program.is_file() {
        return Err(CliError::HostUnavailable(shown!(
            "the service start runs the control daemon at {}, and there is none there",
            Shown::root(&program)
        )));
    }
    can_be_run(&program)
}

/// The service start does not exist on this platform, so there is no program for it to run.
#[cfg(not(unix))]
fn service_program_can_be_run() -> Result<()> {
    Ok(())
}

/// The standalone start's program is there and this user's scheduled task is the one this
/// installation registers: the checks that the start makes after the stop otherwise. There is no
/// mode bit to check on this platform. The task's definition is read as the start reads it, under
/// the environment's service lock, which is given up at once.
#[cfg(windows)]
async fn standalone_can_be_started(environment: &EnvironmentPaths) -> Result<()> {
    let program = standalone_program()?;
    let checking = environment.clone();
    tokio::task::spawn_blocking(move || windows::check_the_task(&checking, &program))
        .await
        .map_err(|error| {
            CliError::Other(shown!(
                "checking this user's scheduled task failed: {}",
                Shown::task(&error)
            ))
        })?
}

/// The service definition is the one kr wrote, and the manager holds nothing else under its label.
/// The environment's service lock that the check takes is given up at once, so that two restarts
/// are not made to wait for each other.
#[cfg(unix)]
async fn service_is_set_up(environment: &EnvironmentPaths) -> std::result::Result<(), Unstartable> {
    let checking = environment.clone();
    match tokio::task::spawn_blocking(move || service_manager::verify(&checking)).await {
        Ok(Ok(verified)) => {
            drop(verified);
            Ok(())
        }
        Ok(Err(service_manager::Refusal::NotSetUp(why))) => Err(Unstartable {
            why,
            remedy: None,
            not_set_up: true,
        }),
        Ok(Err(
            service_manager::Refusal::Failed(why)
            | service_manager::Refusal::NoAnswer(why)
            | service_manager::Refusal::Unread(why)
            | service_manager::Refusal::Refused { why, .. },
        )) => Err(Unstartable {
            why: shown!("the service manager could not be asked: {}", why),
            remedy: None,
            not_set_up: false,
        }),
        Err(error) => Err(Unstartable {
            why: shown!("asking the service manager failed: {}", Shown::task(&error)),
            remedy: None,
            not_set_up: false,
        }),
    }
}

/// This platform has no per-user service manager that this build writes definitions for.
#[cfg(not(unix))]
async fn service_is_set_up(
    _environment: &EnvironmentPaths,
) -> std::result::Result<(), Unstartable> {
    Err(Unstartable {
        why: Shown::said(
            "this environment chooses the service start, which this platform does not have",
        ),
        remedy: Some(Shown::said(
            "Choose the standalone start with kr host startup --set standalone and run kr host \
             restart again, or run kr host stop and start kr-controller yourself.",
        )),
        not_set_up: true,
    })
}

/// Whether a control daemon answers at an environment's endpoint, or nothing listens there.
enum Found {
    /// A daemon answered, and this is the connection to it.
    Answering(Box<Listed>),
    /// Nothing listens at the endpoint; the failure says so.
    Vacant(kr_ipc::IpcError),
}

/// Looks for the daemon of an environment before anything is started: one that answers is the
/// environment's, and one that is there and answers badly, or does not answer, is reported as it is.
async fn find(
    environment: &KnownEnvironment,
    endpoint: &kr_ipc::paths::Endpoint,
    bounds: Bounds,
    majors: &[u16],
) -> Result<Found> {
    match reach(endpoint, bounds.answer, majors).await {
        Reached::Answered(client) => Ok(Found::Answering(client)),
        Reached::Silent => Err(unanswered(shown!(
            "the control daemon listening for environment {} accepted the connection and \
                 did not answer within {} seconds; nothing was started beside it",
            environment.environment_id,
            bounds.answer.as_secs_f64()
        ))),
        Reached::Refused(error) if nothing_listening(&error) => Ok(Found::Vacant(error)),
        Reached::Refused(error) => Err(resolve::not_running(
            &environment.paths,
            &error,
            Shown::said(resolve::SETUP_ACTION),
        )),
    }
}

/// Has this user's scheduled task for the environment start the control daemon, when none answers
/// there, and waits for it to answer: what an update does for a daemon it stopped that this task
/// started. The task is the environment's creator of a daemon on Windows, and `Service` in an
/// update's record means it.
///
/// # Errors
///
/// Returns what [`open_or_start`] returns for a daemon that is there and answers badly, and for a
/// task that is not this installation's or a daemon that did not answer.
#[cfg(windows)]
pub async fn start_by_service(
    environment: &KnownEnvironment,
    majors: &[u16],
) -> Result<Option<Started>> {
    let endpoint = environment.paths.controller_endpoint()?;
    if let Found::Answering(_) = find(environment, &endpoint, BOUNDS, majors).await? {
        return Ok(None);
    }
    let (_, started) = start_by_task(
        &environment.paths,
        &endpoint,
        BOUNDS,
        majors,
        (&Launching::default(), &unseen),
    )
    .await?;
    Ok(started)
}

/// Has this user's service manager start the control daemon of an environment, when none answers
/// there, and waits for it to answer: what an update does for a daemon it stopped that was started
/// by the service.
///
/// The environment's document is not read to choose. The daemon was started by the service, so it is
/// started that way again, whatever the document this command reads says.
///
/// # Errors
///
/// Returns what [`open_or_start`] returns for a daemon that is there and answers badly, and for a
/// definition the manager would not take or a daemon that did not answer.
#[cfg(unix)]
pub async fn start_by_service(
    environment: &KnownEnvironment,
    majors: &[u16],
) -> Result<Option<Started>> {
    let endpoint = environment.paths.controller_endpoint()?;
    let error = match find(environment, &endpoint, BOUNDS, majors).await? {
        Found::Answering(_) => return Ok(None),
        Found::Vacant(error) => error,
    };
    let launched = Launching::default();
    let (_, started) = managed(
        &environment.paths,
        &endpoint,
        &error,
        BOUNDS,
        majors,
        (&launched, &unseen),
    )
    .await
    .map_err(|error| launched.with_ask(error))?;
    Ok(started)
}

/// Why the Windows login entry's start is refused before anything is claimed: the environment the
/// entry was written for is not this installation's own, or the document does not choose the
/// standalone start, which is the scheduled task the entry asks. `own` is the environment this
/// installation has recorded with its document, `None` where it has none. A document that cannot
/// be used is refused in its own words, which say how to put it right.
#[cfg(any(windows, test))]
fn login_start_refusal(
    asked: kr_protocol::ids::EnvironmentId,
    own: Option<(kr_protocol::ids::EnvironmentId, &Chosen)>,
) -> Option<Shown> {
    let Some((own, chosen)) = own else {
        return Some(shown!(
            "this installation has no environment of its own, so nothing was started for \
             environment {}",
            asked
        ));
    };
    if asked != own {
        return Some(shown!(
            "the login entry was written for environment {}, and this installation's own is {}; \
             nothing was started",
            asked,
            own
        ));
    }
    let why = match chosen.controller {
        Some(ControllerStartup::Standalone) => return None,
        Some(startup) => shown!(
            "environment {} chooses the {} start instead",
            own,
            startup.as_str()
        ),
        // A document that cannot be used says once what is wrong and how to put it right, and
        // choosing a start does not mend it.
        None if chosen.state.is_a_problem() => {
            return Some(shown!(
                "the login entry starts the control daemon through the standalone start; nothing \
                 was started; {}",
                chosen.setup_action()
            ));
        }
        None => chosen.nothing_chosen(),
    };
    Some(shown!(
        "the login entry starts the control daemon through the standalone start, and {}; nothing \
         was started; {}",
        why,
        chosen.setup_action()
    ))
}

/// Whether `text` names a place from the root of a drive or a share, as places are spelled on
/// Windows: `C:\x` or `C:/x`, `\\server\share` and the verbatim `\\?\C:\x`. The current directory
/// of a drive, `C:x`, and a place from the root of the current drive, `\x`, name a place only
/// where a process runs, so they are not one.
#[cfg(any(windows, test))]
fn from_a_root(text: &str) -> bool {
    match text.as_bytes() {
        [drive, b':', separator, ..] => {
            drive.is_ascii_alphabetic() && matches!(separator, b'\\' | b'/')
        }
        [b'\\' | b'/', b'\\' | b'/', ..] => true,
        _ => false,
    }
}

/// Why this shell's two roots are not the ones the account gives a process it starts, in words,
/// for the first that is not: the entry runs under the account's environment, so the task a start
/// asks for would serve other roots than the ones this command found. `shell` is the runtime root
/// and the state root this command resolved; `account` is the account's environment with its names
/// in capitals.
///
/// A root of the account is its own `KR_RUNTIME_DIR` or `KR_STATE_DIR` where it has one, and else
/// the default below its `LOCALAPPDATA`, as `kr_ipc::paths` derives them, so a variable this shell
/// sets to the account's default is the same root, and a variable the account sets and this shell
/// does not is a different one when the two places differ. A root of the account that does not
/// start at a drive or a share names no place without a directory to resolve it in, so it is
/// refused, and so is a `LOCALAPPDATA` that does not, before the defaults are made from it.
#[cfg(any(windows, test))]
fn root_not_the_accounts(
    (runtime, state): (&str, &str),
    account: &std::collections::BTreeMap<String, String>,
) -> Option<Shown> {
    let local = account.get("LOCALAPPDATA").cloned();
    [
        (
            "runtime",
            runtime,
            kr_ipc::paths::RUNTIME_DIR_VARIABLE,
            r"KalaReach\run",
        ),
        (
            "state",
            state,
            kr_ipc::paths::STATE_DIR_VARIABLE,
            "KalaReach",
        ),
    ]
    .into_iter()
    .find_map(|(what, shell, variable, below)| {
        let given = match (account.get(variable), &local) {
            (Some(value), _) => value.clone(),
            // The default roots are the base with the directories joined to it, as `HostPaths`
            // does; a base that is no place from a drive's or a share's root, such as `C:`, makes
            // `C:KalaReach`, which resolves from the drive's current directory.
            (None, Some(base)) if !from_a_root(base) => {
                return Some(shown!(
                    "the account's LOCALAPPDATA, {}, does not start at a drive or a share, so its \
                     default {} root cannot be compared with this shell's; nothing was started",
                    Shown::root(std::path::Path::new(base)),
                    what
                ));
            }
            (None, Some(base)) => format!(r"{}\{below}", base.trim_end_matches(['\\', '/'])),
            (None, None) => {
                return Some(shown!(
                    "the account gives neither {} nor LOCALAPPDATA, so its {} root cannot be told; \
                     nothing was started",
                    variable,
                    what
                ));
            }
        };
        if !from_a_root(&given) {
            return Some(shown!(
                "the account's {} root, {}, does not start at a drive or a share, so it cannot be \
                 compared with this shell's; nothing was started",
                what,
                Shown::root(std::path::Path::new(&given))
            ));
        }
        (!crate::update::same_place(shell, &given)).then(|| {
            shown!(
                "this shell's {} root, {}, is not the account's, {}; nothing was started",
                what,
                Shown::root(std::path::Path::new(shell)),
                Shown::root(std::path::Path::new(&given))
            )
        })
    })
}

/// Why this shell's roots cannot be taken for the account's, given what the account's environment
/// read as: an environment that could not be read, a root that is not text, or the roots'
/// difference.
#[cfg(any(windows, test))]
fn roots_refusal(
    paths: &HostPaths,
    account: std::io::Result<kr_ipc::starter::AccountEnvironment>,
) -> Option<Shown> {
    let account = match account {
        Ok(account) => account,
        Err(error) => {
            return Some(shown!(
                "the account's environment could not be read: {}; nothing was started",
                Shown::io(&error)
            ));
        }
    };
    // A root the account sets to a value that is not text is one `HostPaths` keeps, whatever the
    // defaults below its `LOCALAPPDATA` are: it is refused before they are made.
    if let Some(name) = account.roots_not_text.first() {
        return Some(shown!(
            "the account's {} is not text, so its root cannot be compared with this shell's; \
             nothing was started",
            *name
        ));
    }
    let (Some(runtime), Some(state)) = (paths.runtime_root().to_str(), paths.state_root().to_str())
    else {
        return Some(Shown::said(
            "a root of this shell is not text, so it cannot be compared with the account's; \
             nothing was started",
        ));
    };
    root_not_the_accounts((runtime, state), &account.variables)
}

/// Adds one line to the environment's `controller.log` through the checked append, when its state
/// directory is there: a refusal never makes that directory, but the append makes the file where
/// the directory is and the file is not, and a log that cannot be used leaves the words to the
/// command's own failure.
#[cfg(windows)]
fn note_in_the_log(environment: &EnvironmentPaths, line: &str) {
    use std::io::Write as _;

    if !environment.state_dir().is_dir() {
        return;
    }
    let path = environment.state_dir().join(LOG_FILE);
    if let Ok(mut file) = Log::opened(&path, kr_ipc::starter::LogAccess::Append) {
        let _ = writeln!(file, "kr host login-item start: {line}");
    }
}

/// `kr host login-item start` with what it asks of the host handed in: `roots` says why this
/// shell's roots are not the account's, `start` has the scheduled task start the daemon, and `note`
/// adds one line to an environment's log.
///
/// Every refusal comes before a claim is left or the task is run: an environment that is not this
/// installation's own (named from the recorded identity, which this never makes), a document that
/// does not choose the standalone start, and roots that are not the account's. A refusal for this
/// installation's own environment is also one line in its log; one for another environment goes to
/// standard error alone, never to that environment's log. What the start returns after that is the
/// task's own: a daemon that already answers is left as it is, and a failure of the start is also
/// one line in the log, whatever the start left behind.
///
/// # Errors
///
/// Returns the refusal or what the start returns.
#[cfg(any(windows, test))]
async fn login_start_with(
    paths: &HostPaths,
    asked: &str,
    roots: impl FnOnce(&HostPaths) -> Option<Shown>,
    start: impl AsyncFnOnce(KnownEnvironment) -> Result<()>,
    note: impl Fn(&EnvironmentPaths, &str),
) -> Result<()> {
    let asked = asked
        .parse::<kr_protocol::ids::EnvironmentId>()
        .map_err(|_| {
            CliError::Usage(Shown::said(
                "the environment given is not an environment identifier",
            ))
        })?;
    let own = paths.recorded_environment_id()?;
    let chosen = own.map(|id| (id, Chosen::read(&paths.environment(id))));
    let refusal = login_start_refusal(asked, chosen.as_ref().map(|(id, chosen)| (*id, chosen)))
        .or_else(|| roots(paths));
    if let Some(words) = refusal {
        if own == Some(asked) {
            note(&paths.environment(asked), &words.to_string());
        }
        return Err(CliError::HostUnavailable(words));
    }
    let environment = KnownEnvironment {
        environment_id: asked,
        paths: paths.environment(asked),
    };
    match start(environment).await {
        Ok(()) => Ok(()),
        Err(error) => {
            note(&paths.environment(asked), &error.to_string());
            Err(error)
        }
    }
}

/// `kr host login-item start`, what the Windows login entry runs when the account logs on: the
/// start of this installation's control daemon through its scheduled task, as `kr new` makes it,
/// with the roots held to the account's and the refusals written to `controller.log`.
///
/// # Errors
///
/// Returns the refusal or what the start returns for a task that is not this installation's or a
/// daemon that did not answer.
#[cfg(windows)]
pub async fn login_start(paths: &HostPaths, asked: &str) -> Result<()> {
    login_start_with(
        paths,
        asked,
        |paths| roots_refusal(paths, kr_ipc::starter::account_environment()),
        async |environment: KnownEnvironment| {
            start_by_service(&environment, &[]).await.map(|_started| ())
        },
        note_in_the_log,
    )
    .await
}

/// The client of a daemon found by a look that listed no other major than this command's: the
/// daemon states this command's major, or the look would not have admitted it.
pub(crate) fn ours(listed: Listed) -> Result<LocalClient> {
    match listed {
        Listed::Ours(client) => Ok(*client),
        Listed::Other(_) => Err(CliError::Other(Shown::said(
            "the control daemon states another public major than this command does",
        ))),
    }
}

/// What one attempt to reach a daemon found.
pub(crate) enum Reached {
    /// A daemon answered, and this is the connection to it.
    Answered(Box<Listed>),
    /// Something accepted the connection and did not answer within the bound.
    Silent,
    /// The connection failed.
    Refused(kr_ipc::IpcError),
}

/// Makes one attempt to reach the daemon at `endpoint`, the connection and its hello together
/// bounded by `bound`.
pub(crate) async fn reach(
    endpoint: &kr_ipc::paths::Endpoint,
    bound: Duration,
    majors: &[u16],
) -> Reached {
    match tokio::time::timeout(
        bound,
        LocalClient::connect_listing(endpoint, LocalClientKind::Cli, crate::build_id(), majors),
    )
    .await
    {
        Ok(Ok(client)) => Reached::Answered(Box::new(client)),
        Ok(Err(error)) => Reached::Refused(error),
        Err(_) => Reached::Silent,
    }
}

/// The failure a daemon that does not answer in time ends `kr new` with.
fn unanswered(message: Shown) -> CliError {
    CliError::Unfinished {
        code: kr_protocol::error::ErrorCode::EnvironmentUnavailable,
        message,
    }
}

/// Whether a failure to reach a daemon says that nothing is listening, rather than that something
/// answered and could not be used.
pub(crate) fn nothing_listening(error: &kr_ipc::IpcError) -> bool {
    matches!(
        error,
        kr_ipc::IpcError::Socket { source, .. }
            if matches!(
                source.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
            )
    )
}

/// Where the reads of a start tell what they saw.
pub(crate) type Seen<'a> = &'a (dyn Fn(Sight) + Sync);

/// A start whose reads are told to no one.
pub(crate) fn unseen(_: Sight) {}

/// What the check between a wait's attempts decides.
enum Step<S> {
    /// Go on waiting.
    Continue,
    /// Stop waiting now, for the reason it holds.
    Stop(S),
}

/// How a wait for a daemon's answer ended without one.
enum Waited<S> {
    /// The deadline passed; this is what the last attempt found.
    Deadline(Shown),
    /// The check between attempts stopped the wait.
    Stopped(S),
}

/// Waits for `attempt` and asks `between` every `tick` while it is still pending.
///
/// `Stop` ends the wait with the attempt left unfinished, so something that accepts a connection
/// and never answers cannot hide that the start has ended. `Continue` leaves the one attempt where
/// it is: a tick never starts another.
async fn until_stopped<T, S>(
    tick: Duration,
    attempt: impl std::future::Future<Output = T>,
    between: &mut impl FnMut() -> Step<S>,
) -> std::result::Result<T, S> {
    let mut attempt = std::pin::pin!(attempt);
    let mut ticks = tokio::time::interval(tick);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // An interval's first tick is at once; the check is for an attempt that stays pending.
    ticks.tick().await;
    loop {
        tokio::select! {
            biased;
            found = &mut attempt => return Ok(found),
            _ = ticks.tick() => {
                if let Step::Stop(why) = between() {
                    return Err(why);
                }
            }
        }
    }
}

/// Tries the daemon at `endpoint` until one answers or `deadline` passes, each attempt bounded by
/// what is left of the deadline, and runs `between` while an attempt is pending and after every
/// attempt that failed. Each attempt is told to `seen` as it is made and ends: that it began, and
/// what it gave where no daemon answered. An attempt that `between` stopped while it was pending is
/// told as begun and no more. The attempt that finds a daemon is told by the caller, which holds
/// the connection.
///
/// Returns the connection, or why the wait ended without one: what the last attempt found at the
/// deadline, or what `between` stopped it for.
async fn answered_by<S>(
    endpoint: &Endpoint,
    deadline: tokio::time::Instant,
    majors: &[u16],
    seen: Seen<'_>,
    mut between: impl FnMut() -> Step<S>,
) -> std::result::Result<Listed, Waited<S>> {
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        seen(Sight::Began);
        let attempt = reach(endpoint, left, majors);
        let found = until_stopped(TICK, attempt, &mut between)
            .await
            .map_err(Waited::Stopped)?;
        let last = match found {
            Reached::Answered(client) => return Ok(*client),
            Reached::Silent => {
                seen(Sight::Gave(Gave::NothingInTime));
                Shown::said("the endpoint accepted the connection and did not answer")
            }
            Reached::Refused(error) => {
                seen(Sight::Gave(gave_by_the_greeting(&error)));
                Shown::ipc(&error)
            }
        };
        if let Step::Stop(why) = between() {
            return Err(Waited::Stopped(why));
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(Waited::Deadline(last));
        }
        tokio::time::sleep(
            RETRY.min(deadline.saturating_duration_since(tokio::time::Instant::now())),
        )
        .await;
    }
}

/// One last look for a daemon, after a start stopped waiting: another command's daemon may have
/// answered while the one this start ran ended. The look is told to `seen` as an attempt of the
/// start is: that it began, and what it gave where no daemon answered.
async fn last_look(endpoint: &Endpoint, majors: &[u16], seen: Seen<'_>) -> Option<Listed> {
    seen(Sight::Began);
    match reach(endpoint, LAST_LOOK, majors).await {
        Reached::Answered(client) => Some(*client),
        Reached::Silent => {
            seen(Sight::Gave(Gave::NothingInTime));
            None
        }
        Reached::Refused(error) => {
            seen(Sight::Gave(gave_by_the_greeting(&error)));
            None
        }
    }
}

/// What a line of the daemon's log is checked against before this command repeats what it
/// reports.
#[derive(Clone, Copy)]
struct Expect<'a> {
    /// The environment the start is for: a listen line names one of its endpoints.
    environment: &'a EnvironmentPaths,
    /// The process this command started, where it holds one: the line's writer is that process.
    daemon: Option<u32>,
}

impl Expect<'_> {
    /// The record `line` holds when it is a listen line exactly, for the endpoint this command
    /// computes for its role in this environment and, where there is a process, written by it.
    ///
    /// The log is shared by every start of the environment, so a line is not taken for this
    /// start's daemon's because it is the last.
    fn listen_line(self, line: &str) -> Option<ListenLine> {
        let listen = ListenLine::parse(line)?;
        let endpoint = endpoint_of(self.environment, listen.role)?;
        (listen.path == endpoint.as_text()
            && self.daemon.is_none_or(|daemon| daemon == listen.daemon))
        .then_some(listen)
    }

    /// Whether `library`, the record a daemon writes last when its security library did not start,
    /// carries the number of the process this command started.
    ///
    /// Only where `daemon` is `Some(pid)` and the record's number is that pid: the log is shared by
    /// every start of the environment, and a start that holds no process cannot tell whose record
    /// it is. A number is not a process: a process that took the number of an ended one has it.
    fn owns(self, library: &kr_ipc::listen::LibraryLine) -> bool {
        self.daemon == Some(library.daemon)
    }
}

/// The endpoint this command computes for one of the daemon's three.
fn endpoint_of(environment: &EnvironmentPaths, role: ListenRole) -> Option<Endpoint> {
    match role {
        ListenRole::Rendezvous => environment.rendezvous_endpoint(),
        ListenRole::Control => environment.controller_endpoint(),
        ListenRole::Transfer => environment.attachment_chunk_endpoint(),
    }
    .ok()
}

/// Stops a wait when the log's last line since the start began is a listen line `expect` takes:
/// a daemon that gets that far has ended, and another start's daemon would end the same way.
///
/// The task's wait holds no process, so no line of its log can be vouched for as a library start's.
#[cfg(windows)]
fn stop_on_listen_line(log: &Log, expect: Expect<'_>) -> Step<ListenLine> {
    log.listen_line(expect).map_or(Step::Continue, Step::Stop)
}

/// Why a wait stopped on the log's last line.
#[cfg(unix)]
enum Stopped {
    /// The daemon could not bind one of its endpoints.
    Listen(ListenLine),
    /// The daemon's security library did not start.
    Library,
}

/// Stops a wait when the log's last line since the start began is one `expect` takes: a refused
/// bind or a library that did not start. A daemon that gets that far has ended, and another
/// start's daemon would end the same way.
#[cfg(unix)]
fn stop_on_last_line(log: &Log, expect: Expect<'_>) -> Step<Stopped> {
    if log.library_line(expect).is_some() {
        return Step::Stop(Stopped::Library);
    }
    log.listen_line(expect)
        .map_or(Step::Continue, |line| Step::Stop(Stopped::Listen(line)))
}

/// What a start says when its daemon wrote that its security library did not start.
#[cfg(unix)]
fn library_unstarted(log: &Log) -> Shown {
    let words = kr_crypto::start::words(kr_crypto::start::Ask::Command);
    shown!(
        "the control daemon did not start: {}; what it writes is in {}. {}",
        words.cause,
        Shown::root(&log.path),
        words.ask
    )
}

/// What a refused bind says, in this command's words, from the evidence the daemon's line gave.
///
/// A refusal that cannot show who holds the endpoint, `unanswered`, adds the endpoints the daemon
/// binds after it: nothing has looked at those, and each can be in the same state. The ones it
/// bound before were let go again with the failure, so they are not named.
fn listen_said(line: &ListenLine, environment: &EnvironmentPaths) -> Shown {
    let later: Vec<(&'static str, Endpoint)> = ListenRole::ALL
        .into_iter()
        .skip_while(|role| *role != line.role)
        .skip(1)
        .filter_map(|role| Some((role.word(), endpoint_of(environment, role)?)))
        .collect();
    if !matches!(line.refusal, ListenRefusal::Unanswered) || later.is_empty() {
        return Shown::listen(&line.path, &line.refusal, Some(TRY_AGAIN));
    }
    let said = Shown::listen(&line.path, &line.refusal, None);
    let others = Shown::joined(
        later.iter().map(|(role, endpoint)| {
            shown!(
                "its {} endpoint {}",
                *role,
                Shown::host_path(endpoint.as_path())
            )
        }),
        " and ",
    );
    let them = if later.len() == 1 { "it" } else { "them" };
    shown!(
        "{}; {} can be in the same state; look at {} the same way before you {}",
        said,
        others,
        them,
        TRY_AGAIN
    )
}

/// What a daemon's log says when its last line is a refused bind this command can vouch for.
fn listen_report(line: &ListenLine, environment: &EnvironmentPaths) -> Shown {
    shown!(
        "its log reports that it could not listen on its {} endpoint {}",
        line.role.word(),
        listen_said(line, environment)
    )
}

/// The control daemon the standalone start runs, and the service definition names: the one of the
/// installation this command is part of.
///
/// A command of an installed release names the daemon through the store's `current`, so a
/// service definition written now starts the daemon of whichever release an update has made
/// current since, and never the one of a release an update has left behind. Anywhere else the
/// link a command was run through is followed first, so a `kr` reached through a link on the
/// search path finds the daemon beside the program itself rather than beside the link. It is
/// never looked for on the search path.
///
/// This is the path to write down. A daemon started now is started from `daemon_program_now`.
///
/// # Errors
///
/// Returns [`CliError::HostUnavailable`] when where this command is installed cannot be read.
pub fn daemon_program() -> Result<PathBuf> {
    let unreadable = |error: std::io::Error| {
        CliError::HostUnavailable(shown!(
            "the standalone start runs the control daemon installed beside this command, and \
             where this command is installed could not be read: {}",
            Shown::io(&error)
        ))
    };
    let running = kr_ipc::install::this_process().map_err(|_| {
        CliError::HostUnavailable(Shown::said(
            "the standalone start runs the control daemon installed beside this command, and \
             which installation this command is could not be read",
        ))
    })?;
    if running.store().is_some() {
        return Ok(running.stable(kr_ipc::install::Program::Controller));
    }
    let this = kr_ipc::install::image_path()
        .and_then(std::fs::canonicalize)
        .map_err(unreadable)?;
    // Resolved on Windows, a path carries the verbatim prefix, which the task that runs the daemon
    // would then carry too: the same place is named without it.
    #[cfg(windows)]
    let this = kr_controller::supervision::windows::without_verbatim_prefix(this);
    let directory = this.parent().ok_or_else(|| {
        unreadable(std::io::Error::other(Shown::said(
            "this command's path has no directory",
        )))
    })?;
    Ok(directory.join(format!("kr-controller{}", std::env::consts::EXE_SUFFIX)))
}

/// The control daemon to start now: [`daemon_program`], except that a command of an installed
/// release starts the daemon of the release `current` names, with the link read once, and the hold
/// that keeps that release on disk until the daemon has a hold of its own.
///
/// The path has no link in it, so the start walks nothing a switch replaces, and it starts the one
/// release that was read. A daemon of a release that is not current when it takes its environment
/// ends there and says so, as it would had it been started through the link a moment earlier.
///
/// # Errors
///
/// Returns [`CliError::HostUnavailable`] when where this command is installed cannot be read, or
/// when the store has no current release to start the daemon of.
#[cfg(unix)]
fn daemon_program_now() -> Result<(PathBuf, Option<kr_ipc::install::CurrentRelease>)> {
    let recorded = daemon_program()?;
    let Some(store) = kr_ipc::install::this_process()
        .ok()
        .and_then(kr_ipc::install::Running::store)
    else {
        return Ok((recorded, None));
    };
    match store.hold_current() {
        Ok(Some(current)) => Ok((
            current.program(kr_ipc::install::Program::Controller),
            Some(current),
        )),
        Ok(None) => Err(CliError::HostUnavailable(shown!(
            "the standalone start runs the control daemon of the current release, and the store \
             at {} names none",
            Shown::root(store.root())
        ))),
        Err(error) => Err(CliError::HostUnavailable(shown!(
            "the standalone start runs the control daemon of the current release, and which \
             release that is could not be read: {}",
            crate::update::said(&error)
        ))),
    }
}

/// The daemon program the standalone start runs now, with the hold that keeps its release on disk,
/// where the program is there: what the start checks before it makes anything, and what a restart
/// checks before it stops anything.
#[cfg(unix)]
fn standalone_program() -> Result<(PathBuf, Option<kr_ipc::install::CurrentRelease>)> {
    let (program, held) = daemon_program_now()?;
    if !program.is_file() {
        return Err(CliError::HostUnavailable(shown!(
            "the standalone start runs the control daemon at {}, and there is none there",
            Shown::root(&program)
        )));
    }
    Ok((program, held))
}

/// Starts the daemon detached from this command and waits for it to answer.
///
/// It inherits this command's environment, as a daemon started by hand from the same shell does.
#[cfg(unix)]
async fn standalone(
    paths: &HostPaths,
    environment: &EnvironmentPaths,
    endpoint: &kr_ipc::paths::Endpoint,
    bounds: Bounds,
    launched: &Launching,
    seen: Seen<'_>,
) -> Result<(LocalClient, Option<Started>)> {
    // Held until the daemon answers or the start fails; the daemon takes its own hold on starting.
    let (program, _held) = standalone_program()?;
    // The directories the daemon works and writes in. It creates them itself as well, and both are
    // the same idempotent creation.
    environment.create()?;
    let log = Log::open(&environment.state_dir().join(LOG_FILE))?;
    let mut child = std::process::Command::new(&program)
        .arg("--runtime-dir")
        .arg(paths.runtime_root())
        .arg("--state-dir")
        .arg(paths.state_root())
        .arg("--own-session")
        .current_dir(environment.state_dir())
        .stdin(std::process::Stdio::null())
        .stdout(log.output()?)
        .stderr(log.output()?)
        .spawn()
        .map_err(|error| {
            CliError::HostUnavailable(shown!(
                "the control daemon {} could not be started: {}",
                Shown::root(&program),
                Shown::io(&error)
            ))
        })?;
    let started = Started {
        pid: Some(child.id()),
        start: ControllerStartup::Standalone,
        manager: None,
    };
    launched.start_made(started);
    let deadline = tokio::time::Instant::now() + bounds.start;
    let expect = Expect {
        environment,
        daemon: Some(child.id()),
    };
    // The daemon this command started, or the one another command started first: either way the
    // environment has its daemon, and it is the one the lock let through. The one started here is
    // collected as soon as it ends, so a daemon that could not take the environment is not left
    // waiting on this command. Once it has ended, and its log's last line says which endpoint it
    // could not listen on, the wait stops: nothing more will come of it. Any other end waits out
    // the bound, so commands that start a daemon at once converge on the one that holds the
    // environment.
    let last = match answered_by(endpoint, deadline, &[], seen, || {
        if child.try_wait().ok().flatten().is_none() {
            return Step::Continue;
        }
        stop_on_last_line(&log, expect)
    })
    .await
    {
        Ok(client) => return Ok((ours(client)?, Some(started))),
        Err(Waited::Deadline(last)) => last,
        Err(Waited::Stopped(stopped)) => {
            // The wait stops only for a daemon that was seen to end, which starts nothing, so no
            // requested daemon may still come up.
            launched.process_ended();
            if let Some(listed) = last_look(endpoint, &[], seen).await {
                return Ok((ours(listed)?, Some(started)));
            }
            return Err(unanswered(match stopped {
                Stopped::Listen(line) => shown!(
                    "the control daemon this command started for environment {} (process {}) \
                     ended; {}; what it writes is in {}",
                    environment.environment_id(),
                    child.id(),
                    listen_report(&line, environment),
                    Shown::root(&log.path)
                ),
                Stopped::Library => library_unstarted(&log),
            }));
        }
    };
    let ended = child.try_wait().ok().flatten();
    if ended.is_some() {
        // A process that was seen to end starts nothing, so no requested daemon may still come up.
        launched.process_ended();
    }
    let state = ended.map_or_else(
        || Shown::said("it is still running"),
        |status| shown!("it has ended ({})", status),
    );
    let said = log.said("its log holds nothing since it started", expect);
    Err(unanswered(shown!(
        "the control daemon this command started for environment {} (process {}) did not \
             answer within {} seconds: {}; {}, and {}; what it writes is in {}",
        environment.environment_id(),
        child.id(),
        bounds.start.as_secs(),
        last,
        state,
        said,
        Shown::root(&log.path)
    )))
}

/// Starts a control daemon as a daemon was started before an update stopped it: `program`, the
/// daemon of the release `current` names, with the arguments it was started with and in the
/// directory it was started in, writing where the standalone start's daemon writes.
///
/// It does not wait for the daemon to answer; an update waits for each daemon it starts to answer
/// as a daemon of the release it made current, and then collects the child if it has ended.
///
/// # Errors
///
/// Returns the failure to open the log or to start the program.
#[cfg(unix)]
pub(crate) fn start_as_before(
    environment: &EnvironmentPaths,
    program: &std::path::Path,
    arguments: &[String],
    working_directory: &std::path::Path,
    variables: Option<&[kr_protocol::update::PathVariable]>,
) -> Result<std::process::Child> {
    environment.create()?;
    let log = Log::open(&environment.state_dir().join(LOG_FILE))?;
    let mut command = std::process::Command::new(program);
    // Each variable the daemon had that decides where it keeps something is given again with the
    // value it had, or taken away where it had none, whatever this command's own environment holds;
    // everything else is this command's, as it always was. A record that states none is a daemon an
    // earlier release recorded, which is started in this command's environment.
    for variable in variables.unwrap_or_default() {
        match variable.value.as_ref() {
            Some(value) => command.env(&variable.name, value),
            None => command.env_remove(&variable.name),
        };
    }
    command
        .args(arguments)
        .current_dir(working_directory)
        .stdin(std::process::Stdio::null())
        .stdout(log.output()?)
        .stderr(log.output()?)
        .spawn()
        .map_err(|error| {
            CliError::HostUnavailable(shown!(
                "the control daemon {} could not be started: {}",
                Shown::root(program),
                Shown::io(&error)
            ))
        })
}

/// What a failure says of a library record that the log ends with, when it did not see the daemon
/// end on it: that the log ends with a record that a security library did not start, and no more.
/// It says it plainly when the record's number is the one this start holds, and with a note that it
/// may be another start's otherwise. A wait that saw the daemon end has its own words
/// (`library_unstarted`).
fn library_record_said(library: &kr_ipc::listen::LibraryLine, expect: Expect<'_>) -> Shown {
    macro_rules! record {
        () => {
            "the log ends with a record that a security library did not start"
        };
    }
    Shown::said(if expect.owns(library) {
        record!()
    } else {
        concat!(record!(), "; it may not be from this start")
    })
}

/// What a failure says of the last line a daemon's log holds, other than a library record.
///
/// The daemon's refusal of an endpoint it could not bind is said from its fields, in this command's
/// words, when the line is exactly the grammar and names an endpoint of this environment
/// ([`Expect`]). Its refusal of an environment another daemon already holds is said, because it is
/// the daemon's own sentence and names the environment by its identifier. Any other line is
/// whatever the daemon, or a library it uses, wrote, so the failure says that the log holds one and
/// names the log, rather than repeating it.
fn last_line_said(line: &str, expect: Expect<'_>) -> Shown {
    const HELD: &str = "kr-controller: another control daemon already owns environment ";
    if let Some(listen) = expect.listen_line(line) {
        return listen_report(&listen, expect.environment);
    }
    match line
        .strip_prefix(HELD)
        .and_then(|environment| environment.parse::<kr_protocol::ids::EnvironmentId>().ok())
    {
        Some(environment) => shown!(
            "the last line its log holds since it started is: kr-controller: another control \
             daemon already owns environment {}",
            environment
        ),
        None => Shown::said("its log holds a line since it started, which is not repeated here"),
    }
}

/// Notes, in `launched`, the start that a refusal of `manager` says was made. A start command that
/// ran made the request through the manager, whatever it then gave (a failure, no answer within its
/// bound, or an answer that could not be read): the record holds no process number, and the
/// requested daemon may still start. Nothing that kr read clears it. A start command that was not
/// run asked the manager nothing that it may still be doing.
#[cfg(unix)]
fn asked_and_unanswered(
    refusal: service_manager::Refusal,
    manager: service_manager::Manager,
    launched: &Launching,
) -> service_manager::Refusal {
    if refusal.may_still_start() {
        launched.start_made(Started {
            pid: None,
            start: ControllerStartup::Service,
            manager: Some(manager),
        });
    }
    refusal
}

/// What a start says where the service manager's start command ran and ended with a failure, or a
/// signal ended it: the command's failure (`why`) and one clause of what the manager's own record
/// showed in the one read that followed it (`evidence`). It never says that the daemon did not
/// start and never says that kr started it. `library` is the daemon's log, where it holds the
/// library line of the process that the evidence names: the sentence then goes on with a clause
/// that says what that process wrote. The sentence has no full stop; what frames it adds its own.
#[cfg(unix)]
fn start_command_failed(
    id: kr_protocol::ids::EnvironmentId,
    why: &Shown,
    evidence: service_manager::Evidence,
    library: Option<&std::path::Path>,
) -> Shown {
    let failed = shown!(
        "the service manager's start command for environment {} failed: {}",
        id,
        *why
    );
    match evidence {
        service_manager::Evidence::NewProcess(pid) => {
            let recorded = shown!(
                "{}; the manager recorded a new process for the daemon's unit (process {})",
                failed,
                pid
            );
            match library {
                Some(log) => shown!("{}; {}", recorded, library_clause(pid, log)),
                None => recorded,
            }
        }
        service_manager::Evidence::NoNewStart => shown!(
            "{}; the manager's record shows no new process for the daemon's unit",
            failed
        ),
        service_manager::Evidence::NotShown => shown!(
            "{}; what the manager holds does not show whether it started the daemon for this \
             request",
            failed
        ),
    }
}

/// The clause that says what the daemon's log holds of its process `pid`: the library line that
/// process wrote, and where the log is. It has no full stop.
#[cfg(unix)]
fn library_clause(pid: u32, log: &std::path::Path) -> Shown {
    shown!(
        "process {} wrote into the daemon's log, {}, that its security library did not start",
        pid,
        Shown::root(log)
    )
}

/// What a start says where the service manager's start command ran and gave no answer that kr
/// could read: its output could not be read, or waiting for its end failed. It says what kr
/// knows, that the command ran and that there was no answer to read, and it does not say that the
/// manager was asked.
#[cfg(unix)]
fn start_command_unread(id: kr_protocol::ids::EnvironmentId, why: &Shown) -> Shown {
    shown!(
        "the service manager's start command for environment {} ran and gave no answer that kr \
         could read: {}",
        id,
        *why
    )
}

/// What a start says where the service manager's start command gave no daemon. Where the command
/// was not run, because it could not be run or because kr refused before it, the manager started
/// none. Where it was run (`asked`) and gave no answer within its bound, the manager may still start
/// it, so nothing says that it was not started.
#[cfg(unix)]
fn manager_gave_no_start(id: kr_protocol::ids::EnvironmentId, why: &Shown, asked: bool) -> Shown {
    if asked {
        shown!(
            "the service manager was asked to start the control daemon for environment {} and \
             gave no answer: {}",
            id,
            *why
        )
    } else {
        shown!(
            "the service manager did not start the control daemon for environment {}: {}",
            id,
            *why
        )
    }
}

/// Asks this user's service manager to start the daemon from the definition kr wrote, and waits
/// for it to answer.
///
/// The definition is checked before the manager is asked: one that has gone, that kr did not
/// write, or that was changed since is `HOST_NOT_CONFIGURED` with the setup action, and nothing is
/// written or started. The daemon inherits the manager's environment rather than this command's,
/// as every service the manager starts does.
#[cfg(unix)]
async fn managed(
    environment: &EnvironmentPaths,
    endpoint: &kr_ipc::paths::Endpoint,
    error: &kr_ipc::IpcError,
    bounds: Bounds,
    majors: &[u16],
    (launched, seen): (&Launching, Seen<'_>),
) -> Result<(Listed, Option<Started>)> {
    let refused = |refusal| match refusal {
        service_manager::Refusal::NotSetUp(why) => resolve::not_running(environment, error, why),
        service_manager::Refusal::Failed(why) => unanswered(manager_gave_no_start(
            environment.environment_id(),
            &why,
            false,
        )),
        service_manager::Refusal::NoAnswer(why) => unanswered(manager_gave_no_start(
            environment.environment_id(),
            &why,
            true,
        )),
        service_manager::Refusal::Unread(why) => {
            unanswered(start_command_unread(environment.environment_id(), &why))
        }
        service_manager::Refusal::Refused { why, evidence } => unanswered(start_command_failed(
            environment.environment_id(),
            &why,
            evidence,
            None,
        )),
    };
    let blocked = |error: tokio::task::JoinError| {
        CliError::Other(shown!(
            "asking the service manager to start the control daemon failed: {}",
            Shown::task(&error)
        ))
    };
    // The definition first, with the environment's service lock held from here until the manager
    // has been asked: one that is not exactly what kr wrote refuses the start with nothing
    // written, the log included. Each command put to the manager is bounded, and they are waited
    // for off the runtime's own threads.
    let checking = environment.clone();
    let verified = tokio::task::spawn_blocking(move || service_manager::verify(&checking))
        .await
        .map_err(blocked)?
        .map_err(refused)?;
    // The log is checked, and emptied when it has grown too large, before the manager opens it,
    // exactly as for the standalone start; the manager appends to it.
    let log = Log::open(&environment.state_dir().join(LOG_FILE))?;
    let manager = verified.manager();
    let asked = tokio::task::spawn_blocking(move || verified.start())
        .await
        .map_err(blocked)?
        .map_err(|refusal| match refusal {
            // A failed start command after which the manager recorded a new process that wrote
            // the library line into the log since it was opened: the clause says what it wrote,
            // after one look at the log and with no wait.
            service_manager::Refusal::Refused {
                why,
                evidence: evidence @ service_manager::Evidence::NewProcess(pid),
            } if log
                .library_line(Expect {
                    environment,
                    daemon: Some(pid),
                })
                .is_some() =>
            {
                launched.start_made(Started {
                    pid: None,
                    start: ControllerStartup::Service,
                    manager: Some(manager),
                });
                launched.ask_follows(kr_crypto::start::words(kr_crypto::start::Ask::Command).ask);
                unanswered(start_command_failed(
                    environment.environment_id(),
                    &why,
                    evidence,
                    Some(&log.path),
                ))
            }
            refusal => refused(asked_and_unanswered(refusal, manager, launched)),
        })?;
    let started = Started {
        pid: asked.pid,
        start: ControllerStartup::Service,
        manager: Some(asked.manager),
    };
    launched.start_made(started);
    let deadline = tokio::time::Instant::now() + bounds.start;
    let expect = Expect {
        environment,
        daemon: asked.pid,
    };
    let process = asked
        .pid
        .map_or_else(|| Shown::said(""), |pid| shown!(" (process {})", pid));
    // The manager gives no handle on the daemon it started, so the wait stops on the log's last
    // line alone: a daemon that wrote a refused bind has no endpoint to answer on.
    let last = match answered_by(endpoint, deadline, majors, seen, || {
        stop_on_last_line(&log, expect)
    })
    .await
    {
        Ok(client) => return Ok((client, Some(started))),
        Err(Waited::Deadline(last)) => last,
        Err(Waited::Stopped(stopped)) => {
            // The manager named the process, and that process wrote the line and ended with it. The
            // manager's own policy for the job, as it reported it when it was asked, holds no
            // restart, so no requested daemon may still come up. Where no process was named, the
            // policy was not read, or it may restart the daemon (a systemd drop-in can set
            // Restart, and launchd can hold a job loaded with KeepAlive), the line may be another
            // start's daemon's or the manager's next start may follow it, and the requested daemon
            // may still come up. A unit that another unit starts by name is not read, and neither
            // are the other launchd keys that start a job (`StartInterval`,
            // `StartCalendarInterval`, `StartOnMount`, `WatchPaths`, `QueueDirectories`,
            // `Sockets`, `MachServices`, `LaunchEvents`).
            if asked.pid.is_some() && asked.no_restart {
                launched.process_ended();
            }
            if let Some(listed) = last_look(endpoint, majors, seen).await {
                return Ok((listed, Some(started)));
            }
            return Err(unanswered(match stopped {
                Stopped::Listen(line) => shown!(
                    "the control daemon {} started for environment {}{} did not answer; {}; what \
                     it writes is in {}",
                    asked.manager.as_str(),
                    environment.environment_id(),
                    process,
                    listen_report(&line, environment),
                    Shown::root(&log.path)
                ),
                Stopped::Library => library_unstarted(&log),
            }));
        }
    };
    let said = log.said("its log holds nothing since it started", expect);
    Err(unanswered(shown!(
        "the control daemon {} started for environment {}{} did not answer within {} seconds: \
         {}; {}; what it writes is in {}",
        asked.manager.as_str(),
        environment.environment_id(),
        process,
        bounds.start.as_secs(),
        last,
        said,
        Shown::root(&log.path)
    )))
}

/// The service start runs the daemon through a per-user service manager, and this platform has
/// none this build writes definitions for.
#[cfg(not(unix))]
async fn managed(
    environment: &EnvironmentPaths,
    _endpoint: &kr_ipc::paths::Endpoint,
    error: &kr_ipc::IpcError,
    _bounds: Bounds,
    _majors: &[u16],
    _told: (&Launching, Seen<'_>),
) -> Result<(Listed, Option<Started>)> {
    Err(resolve::not_running(
        environment,
        error,
        Shown::said(
            "this environment chooses the service start, which this platform does not have; start \
             the control daemon, kr-controller, for it",
        ),
    ))
}

/// The daemon program the standalone start runs, where it is there: what the start checks before it
/// makes anything, and what a restart checks before it stops anything.
#[cfg(windows)]
fn standalone_program() -> Result<PathBuf> {
    let program = daemon_program()?;
    if !program.is_file() {
        return Err(CliError::HostUnavailable(shown!(
            "the standalone start runs the control daemon at {}, and there is none there; install \
             kr again, then run kr host startup --set standalone",
            Shown::root(&program)
        )));
    }
    Ok(program)
}

/// Has this user's scheduled task for the environment start the daemon, and waits for it to
/// answer.
///
/// The task is checked first, under the environment's lock, as the service start checks its
/// definition: one that is missing, that is not this environment's own, or that is not the one
/// this installation registers is `HOST_NOT_CONFIGURED` with the setup action, and nothing is
/// claimed or run. Then a request to start the daemon is left for the task's starter, and the task
/// is run. The starter takes the request and starts the daemon, with its output appended to the log;
/// the Task Scheduler, not this command, is its creator, so it is in none of this command's jobs.
/// For a command of an installed release the task's program goes through the store's `current`
/// junction, which the Task Scheduler walks as it starts the starter; a start at the moment a switch
/// replaces the junction has not been measured on Windows. The starter starts the daemon by its own
/// image path. The daemon inherits the environment the Task Scheduler gives the user, as every
/// process a task starts does.
///
/// The start has one deadline: the request lapses when this command stops waiting, and the command
/// withdraws it before it says why no daemon answered, so no daemon is started for it after the
/// command has given up. A request no starter took is a task the Task Scheduler did not start: it
/// starts one only in a session where the user is signed in.
#[cfg(windows)]
async fn standalone(
    _paths: &HostPaths,
    environment: &EnvironmentPaths,
    endpoint: &kr_ipc::paths::Endpoint,
    bounds: Bounds,
    launched: &Launching,
    seen: Seen<'_>,
) -> Result<(LocalClient, Option<Started>)> {
    let (client, started) =
        start_by_task(environment, endpoint, bounds, &[], (launched, seen)).await?;
    Ok((ours(client)?, started))
}

/// The start that asks this user's scheduled task for a daemon: no process is known.
#[cfg(windows)]
const THE_TASK_START: Started = Started {
    pid: None,
    start: ControllerStartup::Standalone,
    manager: None,
};

/// [`standalone`], answered by a daemon that states any of `majors` besides this command's own:
/// what an update waits for when the daemon it starts is of a release that lists another.
#[cfg(windows)]
async fn start_by_task(
    environment: &EnvironmentPaths,
    endpoint: &kr_ipc::paths::Endpoint,
    bounds: Bounds,
    majors: &[u16],
    (launched, seen): (&Launching, Seen<'_>),
) -> Result<(Listed, Option<Started>)> {
    let deadline = tokio::time::Instant::now() + bounds.start;
    let program = standalone_program()?;
    environment.create()?;
    // Checked, and emptied when it has grown too large, before the starter opens it: the daemon
    // appends to it.
    let log = Log::open(&environment.state_dir().join(LOG_FILE))?;
    let asking = environment.clone();
    let until = deadline.into_std();
    let asked =
        tokio::task::spawn_blocking(move || windows::ask(&asking, &program, until, bounds.start))
            .await
            .map_err(|error| {
                CliError::Other(shown!(
                    "asking this user's scheduled task to start the control daemon failed: {}",
                    Shown::task(&error)
                ))
            })??;
    launched.start_made(THE_TASK_START);
    wait_for_the_task_start(
        environment,
        endpoint,
        bounds,
        (deadline, majors),
        (launched, seen),
        (&asked, &log),
    )
    .await
}

/// Waits for a daemon to answer after the request for the task's starter was left, and says what
/// this command launched: a daemon that answers is withdrawn against the request, so that no starter
/// the Task Scheduler runs later acts on it, and the task names no process, so the start is never
/// shown to be the daemon that answers.
///
/// The task's starter gives no handle on the daemon, so the wait stops on the log's last line
/// alone, and the request is withdrawn before the failure says anything of it.
#[cfg(windows)]
async fn wait_for_the_task_start(
    environment: &EnvironmentPaths,
    endpoint: &kr_ipc::paths::Endpoint,
    bounds: Bounds,
    (deadline, majors): (tokio::time::Instant, &[u16]),
    (launched, seen): (&Launching, Seen<'_>),
    (asked, log): (&windows::Asked, &Log),
) -> Result<(Listed, Option<Started>)> {
    let started = THE_TASK_START;
    let expect = Expect {
        environment,
        daemon: None,
    };
    let last = match answered_by(endpoint, deadline, majors, seen, || {
        stop_on_listen_line(log, expect)
    })
    .await
    {
        Ok(client) => {
            // A daemon answered, whichever start it came from. The request is withdrawn, so no
            // starter the Task Scheduler runs later acts on it; one that took it already is past
            // the reach of this.
            let withdrawn = kr_ipc::starter::withdraw_claim(environment, asked.request);
            return Ok((
                client,
                launched_after_the_answer(withdrawn, started, launched),
            ));
        }
        Err(Waited::Deadline(last)) => last,
        Err(Waited::Stopped(line)) => {
            if let Some(listed) = last_look(endpoint, majors, seen).await {
                // A daemon answered, whichever start it came from: the request is withdrawn as
                // for an answer that came while the wait lasted.
                let withdrawn = kr_ipc::starter::withdraw_claim(environment, asked.request);
                return Ok((
                    listed,
                    launched_after_the_answer(withdrawn, started, launched),
                ));
            }
            return Err(windows::stopped(environment, asked, &line, log, launched));
        }
    };
    Err(windows::unanswered(
        environment,
        asked,
        bounds.start,
        &last,
        log,
        launched,
    ))
}

/// What this command launched where a daemon answered after it left its request for the task's
/// starter and withdrew it: a request that no starter took was never acted on, so the daemon that
/// answers is not one this command started, and it launched nothing. A request a starter took, or
/// whose taking cannot be told, may have started the daemon that answers, and stays a launch.
#[cfg(windows)]
pub(crate) fn launched_after_the_answer(
    withdrawn: std::result::Result<kr_ipc::starter::Withdrawal, kr_ipc::IpcError>,
    started: Started,
    launched: &Launching,
) -> Option<Started> {
    match withdrawn {
        Ok(kr_ipc::starter::Withdrawal::Withdrawn) => {
            launched.request_withdrawn();
            None
        }
        Ok(kr_ipc::starter::Withdrawal::Taken) | Err(_) => Some(started),
    }
}

/// The log a daemon the standalone start runs writes to, opened once and checked.
struct Log {
    file: std::fs::File,
    path: PathBuf,
    /// Where this start's part of it begins.
    from: u64,
    /// How much of the end of that part a read takes.
    tail: u64,
}

impl Log {
    /// Takes an opened log, emptying it first when it has grown past the limit.
    fn from_file(file: std::fs::File, path: &std::path::Path) -> Result<Self> {
        let failed = |error| CliError::Ipc(kr_ipc::IpcError::io("open", path, error));
        let mut from = file.metadata().map_err(failed)?.len();
        if from > LOG_LIMIT {
            file.set_len(0).map_err(failed)?;
            from = 0;
        }
        Ok(Self {
            file,
            path: path.to_path_buf(),
            from,
            tail: LOG_TAIL,
        })
    }

    /// What a failure says of this start's part of the log: the library record it ends with, its
    /// last line where that is the daemon's own refusal, that it holds a line, `nothing`, the
    /// sentence for a log that holds nothing since the start began, or that it could not be read.
    fn said(&self, nothing: &'static str, expect: Expect<'_>) -> Shown {
        match self.library_record() {
            Ok(Some(library)) => return library_record_said(&library, expect),
            Ok(None) => {}
            Err(error) => return shown!("its log could not be read: {}", Shown::io(&error)),
        }
        match self.last_line() {
            Ok(Some(line)) => last_line_said(&line, expect),
            Ok(None) => Shown::said(nothing),
            Err(error) => shown!("its log could not be read: {}", Shown::io(&error)),
        }
    }

    /// The listen line this start's part of the log ends with, when `expect` takes it.
    fn listen_line(&self, expect: Expect<'_>) -> Option<ListenLine> {
        self.last_line()
            .ok()
            .flatten()
            .and_then(|line| expect.listen_line(&line))
    }

    /// The library line this start's part of the log ends with, when `expect` takes it.
    #[cfg(unix)]
    fn library_line(&self, expect: Expect<'_>) -> Option<kr_ipc::listen::LibraryLine> {
        self.library_record()
            .ok()
            .flatten()
            .filter(|library| expect.owns(library))
    }

    /// The library record this start's part of the log ends with, whoever's number it carries.
    ///
    /// The line is read as it was written, whole: the part must end with a line end, nothing is
    /// trimmed, and a read that begins inside a line, where the tail's cut falls, leaves that piece
    /// out. What is not a whole line is not the record, and the wait goes on.
    fn library_record(&self) -> std::io::Result<Option<kr_ipc::listen::LibraryLine>> {
        let length = self.file.metadata()?.len();
        let begin = self.from.max(length.saturating_sub(self.tail));
        let inside = begin > self.from;
        // A cut read takes the byte before it as well, to see whether it begins a line.
        let bytes = self.read_range(begin - u64::from(inside), length)?;
        let mut text = bytes.as_slice();
        if inside {
            match text.iter().position(|byte| *byte == b'\n') {
                Some(end) => text = &text[end + 1..],
                None => return Ok(None),
            }
        }
        let Some(whole) = text.strip_suffix(b"\n") else {
            return Ok(None);
        };
        let line = whole.rsplit(|byte| *byte == b'\n').next().unwrap_or(whole);
        Ok(std::str::from_utf8(line)
            .ok()
            .and_then(kr_ipc::listen::LibraryLine::parse))
    }

    /// The bytes of the log from `begin` to `end`, read through the handle that was checked.
    fn read_range(&self, begin: u64, end: u64) -> std::io::Result<Vec<u8>> {
        let size = usize::try_from(end.saturating_sub(begin)).map_err(std::io::Error::other)?;
        let mut bytes = vec![0; size];
        let mut read = 0;
        while read < bytes.len() {
            match read_at(&self.file, &mut bytes[read..], begin + read as u64) {
                Ok(0) => break,
                Ok(count) => read += count,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        bytes.truncate(read);
        Ok(bytes)
    }

    /// The last line written since this start began, read through the handle that was checked.
    ///
    /// Several starts can share the log, so the line is the log's rather than certainly this
    /// start's daemon's. A read that fails is that failure, never a log that holds nothing.
    fn last_line(&self) -> std::io::Result<Option<String>> {
        let length = self.file.metadata()?.len();
        let begin = self.from.max(length.saturating_sub(self.tail));
        let bytes = self.read_range(begin, length)?;
        Ok(String::from_utf8_lossy(&bytes)
            .lines()
            .map(str::trim)
            .rfind(|line| !line.is_empty())
            .map(str::to_owned))
    }
}

/// Reads from `file` at `offset`, leaving whatever else holds the file to its own position.
#[cfg(unix)]
fn read_at(file: &std::fs::File, buffer: &mut [u8], offset: u64) -> std::io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, buffer, offset)
}

/// Reads from `file` at `offset`. On Windows a positioned read moves this handle's own position,
/// which nothing here uses: the daemon writes through a handle of its own, and only appends.
#[cfg(windows)]
fn read_at(file: &std::fs::File, buffer: &mut [u8], offset: u64) -> std::io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(file, buffer, offset)
}

#[cfg(windows)]
impl Log {
    /// Opens the log for reading and emptying, never through a link, and takes it only when it is
    /// a regular file whose list grants no account this host does not trust: the checks the
    /// starter makes when it opens the log for the daemon to append to.
    fn open(path: &std::path::Path) -> Result<Self> {
        let file = Self::opened(path, kr_ipc::starter::LogAccess::ReadAndTruncate)?;
        Self::from_file(file, path)
    }

    /// Whether the log can be opened as the start opens it for the daemon to append to, which
    /// empties nothing and leaves nothing open.
    fn check(path: &std::path::Path) -> Result<()> {
        Self::opened(path, kr_ipc::starter::LogAccess::Append).map(drop)
    }

    fn opened(path: &std::path::Path, access: kr_ipc::starter::LogAccess) -> Result<std::fs::File> {
        kr_ipc::starter::open_log(path, access).map_err(|error| match error {
            kr_ipc::IpcError::UntrustedFile { .. } => CliError::HostUnavailable(shown!(
                "{} is not a file of this user's that only this user can read and write, so the \
                 control daemon's output is not written to it; remove it and run the command again",
                Shown::root(path)
            )),
            other => CliError::Ipc(other),
        })
    }
}

#[cfg(unix)]
impl Log {
    /// Opens the log for appending and reading, never through a link and never waiting on it, and
    /// takes it only when it is a regular file of this user's that nobody else can read or write.
    ///
    /// The mode a file is created with says nothing about a file that was already there, and a
    /// FIFO left where the log belongs would hold the start open before its bound began. So what
    /// was opened is checked, rather than what the name was expected to be.
    fn open(path: &std::path::Path) -> Result<Self> {
        Self::from_file(Self::opened(path)?, path)
    }

    /// Whether the log can be opened as the start opens it, which empties nothing and leaves
    /// nothing open.
    fn check(path: &std::path::Path) -> Result<()> {
        Self::opened(path).map(drop)
    }

    fn opened(path: &std::path::Path) -> Result<std::fs::File> {
        use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};

        let failed = |error| CliError::Ipc(kr_ipc::IpcError::io("open", path, error));
        let file = std::fs::OpenOptions::new()
            .read(true)
            .append(true)
            .create(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .map_err(failed)?;
        let about = file.metadata().map_err(failed)?;
        if !about.file_type().is_file()
            || about.uid() != kr_ipc::paths::current_uid()
            || about.mode() & 0o077 != 0
        {
            return Err(CliError::HostUnavailable(shown!(
                "{} is not a file of this user's that only this user can read and write, so the \
                 control daemon's output is not written to it; remove it and run the command again",
                Shown::root(path)
            )));
        }
        Ok(file)
    }

    /// A handle a daemon writes its output through: the same open file, appended to.
    fn output(&self) -> Result<std::fs::File> {
        self.file
            .try_clone()
            .map_err(|error| CliError::Ipc(kr_ipc::IpcError::io("open", &self.path, error)))
    }
}

/// Writes `prior` back as this environment's choice when a write that failed left another one, and
/// says where the choice stands.
///
/// A write can fail after the new document was published: the file is replaced by a rename, and
/// the flush of its directory that follows can fail. So the document is read again, and a choice
/// that is not the prior one is written back as an edit, under the document's own lock, and read
/// again.
#[cfg(any(windows, test))]
fn restore_choice(
    environment: &EnvironmentPaths,
    prior: Option<ControllerStartup>,
    permit: &Permit<'_>,
) -> Shown {
    if Chosen::read(environment).controller == prior {
        return Shown::said("startup.controller is as it was");
    }
    let _ =
        crate::doctor::configuration::apply(environment, &Change::ControllerStartup(prior), permit);
    if Chosen::read(environment).controller == prior {
        Shown::said("startup.controller was written back as it was")
    } else {
        Shown::said("startup.controller is not as it was; run kr host startup to see it")
    }
}

/// The standalone start's scheduled task, as this command says it.
///
/// What was read from the Task Scheduler or from a task is said in this command's own words: which
/// way a task differs, never what it holds; that a task under the name is not this environment's,
/// never whose it is; that the Task Scheduler refused, and its exit code, never what it printed.
#[cfg(any(windows, test))]
pub(crate) mod task {
    use std::path::Path;

    use kr_client::shown;
    use kr_client::shown::Shown;
    use kr_controller::supervision::windows::{
        Difference, ForeignReason, LastResult, LogonType, Outcome, ReadBack, Standing, TaskError,
        task_name,
    };
    use kr_protocol::ids::EnvironmentId;

    /// What a person does to have the environment's task registered, or put right.
    pub const SETUP_ACTION: &str = "run kr host startup --set standalone";

    /// The task's name: `KalaReach-` and the first eight digits of the environment's identifier,
    /// the name the Task Scheduler lists it under in its root folder. It is derived here from a
    /// fixed name and an identifier, so it is said whole, as a path this program derived is.
    pub fn name(environment_id: EnvironmentId) -> Shown {
        Shown::root(Path::new(&task_name(environment_id)))
    }

    /// One way the task differs from the one this installation registers.
    pub fn difference(difference: &Difference) -> Shown {
        match difference {
            Difference::Program { .. } => {
                Shown::said("it runs another program than this installation's kr-controller")
            }
            Difference::Arguments { .. } => {
                Shown::said("it gives its program other arguments than this installation's")
            }
            Difference::WorkingDirectory { .. } => {
                Shown::said("it runs in another directory than the environment's state directory")
            }
            Difference::Actions(count) => shown!("it has {} actions, not one", *count),
            Difference::Triggered => {
                Shown::said("it has a trigger, so it runs without being asked")
            }
            Difference::Logon { found, expected } => shown!(
                "it logs on as {}, not {}",
                found.map_or("something kr does not register", LogonType::as_str),
                expected.as_str()
            ),
            Difference::RunLevel(_) => Shown::said("it runs with more than the least privilege"),
            Difference::NotOnBatteries => Shown::said("it does not start on batteries"),
            Difference::StopsOnBatteries => {
                Shown::said("it stops when the machine goes on batteries")
            }
            Difference::WaitsForIdle => Shown::said("it waits for the machine to be idle"),
            Difference::StopsWhenBusy => Shown::said("it stops when the machine stops being idle"),
            Difference::WaitsForNetwork => Shown::said("it waits for a network"),
            Difference::NotOnDemand => Shown::said("it may not be run when asked"),
            Difference::NotParallel(_) => {
                Shown::said("a second run while one is running is not in parallel")
            }
            Difference::TimeLimited(_) => Shown::said("its runs are limited in time"),
            Difference::Priority(_) => Shown::said("it runs at another priority than the normal 5"),
            Difference::Disabled => Shown::said("it is disabled"),
        }
    }

    /// Every way the task differs, one after another.
    pub fn differences(differences: &[Difference]) -> Shown {
        Shown::joined(differences.iter().map(difference), "; ")
    }

    /// Why a task under the environment's name is not its own.
    pub const fn foreign(reason: &ForeignReason) -> &'static str {
        match reason {
            ForeignReason::Unreadable { .. } => {
                "this user cannot read it, so whose it is cannot be established"
            }
            ForeignReason::Account { .. } => "it runs as another account",
            ForeignReason::Environment { .. } => "it belongs to another environment of this user's",
        }
    }

    /// Why a look at, or a change to, the environment's task did not happen.
    pub fn error(error: &TaskError, environment_id: EnvironmentId) -> Shown {
        let name = name(environment_id);
        match error {
            TaskError::Foreign(foreign) => shown!(
                "a task named {} is registered and is not this environment's own: {}; kr neither \
                 replaces nor removes it",
                name,
                self::foreign(&foreign.reason)
            ),
            TaskError::Scheduler {
                asked,
                outcome: Outcome::Ended(Some(code)),
                ..
            } => shown!(
                "the Task Scheduler did not {} the scheduled task {} (exit code {}); schtasks \
                 /Query /TN {} shows what it holds",
                asked.as_str(),
                name,
                *code,
                name
            ),
            TaskError::Scheduler {
                asked,
                outcome: Outcome::Ended(None),
                ..
            } => shown!(
                "the Task Scheduler did not {} the scheduled task {}; schtasks /Query /TN {} shows \
                 what it holds",
                asked.as_str(),
                name,
                name
            ),
            TaskError::Scheduler {
                asked,
                outcome: Outcome::NotStarted,
                ..
            } => shown!(
                "the Task Scheduler could not be asked to {} the scheduled task {}",
                asked.as_str(),
                name
            ),
            TaskError::Scheduler {
                asked,
                outcome: Outcome::Unseen,
                ..
            } => shown!(
                "the Task Scheduler was asked to {} the scheduled task {} and did not answer in \
                 time, so whether it did cannot be told; schtasks /Query /TN {} shows what it \
                 holds",
                asked.as_str(),
                name,
                name
            ),
            TaskError::ReadBack { found, undone, .. } => {
                let found = match found {
                    ReadBack::Differs(differences) => {
                        shown!(
                            "reads back differently ({})",
                            self::differences(differences)
                        )
                    }
                    ReadBack::Gone => Shown::said("cannot be found"),
                    ReadBack::Foreign(foreign) => shown!(
                        "now reads back as a task that is not this environment's own: {}",
                        self::foreign(&foreign.reason)
                    ),
                    ReadBack::Unread(_) => Shown::said("could not be read back"),
                };
                shown!(
                    "the scheduled task {} was changed and {}; the change was {}",
                    name,
                    found,
                    if *undone { "undone" } else { "not undone" }
                )
            }
            TaskError::Locked(_) => shown!(
                "another change to the scheduled task {} held it for longer than the wait, or its \
                 lock could not be taken",
                name
            ),
            TaskError::Unwritten(_) => shown!(
                "the definition of the scheduled task {} could not be written in the environment's \
                 state directory",
                name
            ),
        }
    }

    /// How the task's last run ended, which is one result for all of its runs.
    pub fn last_result(result: LastResult) -> Shown {
        match result {
            LastResult::NotRun => Shown::said("it has not run since it was registered"),
            LastResult::Running => Shown::said("a run of it is under way"),
            LastResult::Ended(0) => Shown::said("its last run succeeded"),
            LastResult::Ended(code) => shown!(
                "its last run ended with code 0x{}",
                Shown::hexadecimal(u64::from(code))
            ),
        }
    }

    /// The word a report's `--json` form gives a last result.
    pub fn last_result_word(result: LastResult) -> Shown {
        match result {
            LastResult::NotRun => Shown::said("not_run"),
            LastResult::Running => Shown::said("running"),
            LastResult::Ended(code) => shown!("0x{}", crate::shown::hexadecimal_word(code)),
        }
    }

    /// What the environment's task is, read for a person: whose it is, whether it is the one this
    /// installation registers, and whether a start can use it now.
    #[derive(Clone, PartialEq, Eq)]
    pub struct Report {
        /// The environment.
        pub environment_id: EnvironmentId,
        /// Where its task stands, or why that could not be read.
        pub standing: Result<Standing, TaskError>,
        /// Whether the program the task runs, this installation's daemon, is there.
        pub program_present: bool,
        /// The login session this command runs in, when it could be read.
        pub session: Option<u32>,
        /// How the task's last run ended, when it could be read.
        pub last_result: Option<LastResult>,
    }

    impl Report {
        /// Whose the task is: `own`, `absent`, `foreign` or `unknown`.
        pub const fn ownership(&self) -> &'static str {
            match &self.standing {
                Ok(Standing::Owned(_)) => "own",
                Ok(Standing::Absent) => "absent",
                Ok(Standing::Foreign(_)) => "foreign",
                Err(_) => "unknown",
            }
        }

        /// Whether the task is this environment's own, the one this installation registers, and
        /// runs a program that is there.
        pub fn usable(&self) -> bool {
            matches!(&self.standing, Ok(Standing::Owned(differences)) if differences.is_empty())
                && self.program_present
        }

        /// Whose the task is, whether it is valid, and whether a start can use it, apart.
        pub fn describe(&self) -> Shown {
            let name = name(self.environment_id);
            let whose = match &self.standing {
                Ok(Standing::Absent) => {
                    return shown!(
                        "the scheduled task {} is not registered: {} registers it",
                        name,
                        SETUP_ACTION
                    );
                }
                Ok(Standing::Foreign(foreign)) => {
                    return shown!(
                        "a task named {} is registered and is not this environment's own: {}; kr \
                         neither replaces nor removes it",
                        name,
                        self::foreign(&foreign.reason)
                    );
                }
                Err(error) => {
                    return shown!(
                        "the scheduled task {} cannot be read: {}",
                        name,
                        self::error(error, self.environment_id)
                    );
                }
                Ok(Standing::Owned(differences)) => differences,
            };
            let valid = if !whose.is_empty() {
                shown!(
                    "it differs from the one this installation registers: {}; {} repairs it",
                    differences(whose),
                    SETUP_ACTION
                )
            } else if self.program_present {
                Shown::said("it is the one this installation registers")
            } else {
                Shown::said(
                    "it is the one this installation registers, and the program it runs, this \
                     installation's kr-controller, is not there",
                )
            };
            let available = match self.session {
                Some(0) => Shown::said(
                    "this command runs in no interactive session (login session 0), so whether \
                     you are signed in elsewhere is not known here, and the task starts the \
                     daemon only in a session where you are signed in",
                ),
                Some(session) => shown!(
                    "you are signed in to login session {}, where the task can start the daemon",
                    session
                ),
                None => Shown::said(
                    "this command's login session cannot be read, and the task starts the daemon \
                     only in a session where you are signed in",
                ),
            };
            let last = self.last_result.map_or_else(
                || Shown::said("its last result cannot be read"),
                last_result,
            );
            shown!(
                "the scheduled task {} is this environment's own; {}; {}; {}, for all of its \
                 runs; the daemon it starts runs only while you are signed in, so signing out \
                 ends it and every session",
                name,
                valid,
                available,
                last
            )
        }

        /// The report as a command's `--json` output carries it.
        pub fn json(&self) -> crate::output::Document {
            let differences = match &self.standing {
                Ok(Standing::Owned(differences)) => {
                    differences.iter().map(difference).collect::<Vec<_>>()
                }
                _ => Vec::new(),
            };
            crate::output::Document::new()
                .with("name", name(self.environment_id))
                .with("ownership", self.ownership())
                .with(
                    "valid",
                    match &self.standing {
                        Ok(Standing::Owned(found)) => Some(found.is_empty()),
                        _ => None,
                    },
                )
                .with("differences", differences)
                .with("program_present", self.program_present)
                .with("session", self.session)
                .with("interactive", self.session.map(|session| session != 0))
                .with("last_result", self.last_result.map(last_result_word))
                .with("ends_at_sign_out", true)
        }
    }
}

/// What the environment's scheduled task is, for `kr doctor`: reported where the standalone start is
/// chosen, and otherwise only where this environment's own task is still registered.
#[cfg(windows)]
pub(crate) fn task_report(environment: &EnvironmentPaths, selected: bool) -> Option<task::Report> {
    windows::report(environment, selected)
}

/// Whether the environment's scheduled task is the one this installation registers, as an update
/// asks before it stops a daemon that task is to start again: this command's own installation, the
/// daemon through the store's `current`, with nothing about it changed.
///
/// # Errors
///
/// Returns what is wrong with the task, in this command's words, when it is missing, is not this
/// environment's own, or differs from what this installation registers.
#[cfg(windows)]
pub(crate) fn task_is_this_installation_s(
    environment: &EnvironmentPaths,
) -> std::result::Result<(), Shown> {
    windows::check(environment)
}

/// The standalone start on Windows: this user's scheduled task for the environment, which the
/// setup step registers and `kr new` runs.
#[cfg(windows)]
mod windows {
    use std::path::Path;
    use std::time::Duration;

    use kr_client::shown;
    use kr_client::shown::{Said as _, Shown};
    use kr_controller::supervision;
    use kr_controller::supervision::windows::{
        Registration, Standing, TaskChange, TaskDefinition, TaskError,
    };
    use kr_ipc::install::Permit;
    use kr_ipc::paths::EnvironmentPaths;
    use kr_ipc::starter::Withdrawal;
    use kr_protocol::hostinfo::configuration::{Change, ControllerStartup};
    use kr_protocol::scalars::Uuid;

    use super::task;
    use crate::error::{CliError, Result};

    /// The task this installation registers for `environment`: this user's, logging on where the
    /// user is signed in, and running `program`, the daemon [`super::daemon_program`] names, as the
    /// environment's starter.
    fn definition(environment: &EnvironmentPaths, program: &Path) -> Result<TaskDefinition> {
        let user = kr_ipc::starter::current_user_sid().map_err(|error| {
            CliError::HostUnavailable(shown!(
                "this account's security identifier could not be read: {}",
                Shown::io(&error)
            ))
        })?;
        Ok(TaskDefinition::for_setup(user, environment, program))
    }

    /// What `kr host startup` did to the environment's task.
    pub struct TaskChanged {
        /// What changed.
        change: TaskChange,
        /// A task under the name that `--clear` left, and why.
        left: Option<TaskError>,
    }

    impl TaskChanged {
        /// What was done, for a person.
        pub fn describe(&self, environment_id: kr_protocol::ids::EnvironmentId) -> Shown {
            let name = task::name(environment_id);
            let done = match &self.change {
                TaskChange::Unchanged if self.left.is_some() => Shown::said("nothing was removed"),
                TaskChange::Unchanged => shown!("the scheduled task {} needed no change", name),
                TaskChange::Registered => shown!("registered the scheduled task {}", name),
                TaskChange::Repaired { .. } => shown!(
                    "registered the scheduled task {} again, as this installation registers it",
                    name
                ),
                TaskChange::Removed { .. } => shown!(
                    "removed the scheduled task {}; a daemon or worker it started keeps running",
                    name
                ),
            };
            match &self.left {
                Some(left) => shown!(
                    "{}; left {}: {}",
                    done,
                    name,
                    task::error(left, environment_id)
                ),
                None => done,
            }
        }

        /// What was done, as a command's `--json` output carries it.
        pub fn json(&self) -> crate::output::Document {
            crate::output::Document::new()
                .with(
                    "change",
                    match &self.change {
                        TaskChange::Unchanged => "unchanged",
                        TaskChange::Registered => "registered",
                        TaskChange::Repaired { .. } => "repaired",
                        TaskChange::Removed { .. } => "removed",
                    },
                )
                .with("left", self.left.is_some())
        }
    }

    /// Brings the environment's task in line with `startup` and then writes `change`, the
    /// document's edit, with the environment's lock held by the caller.
    ///
    /// Choosing the standalone start registers the task, or repairs this environment's own; a task
    /// under the name that is not this environment's is refused with nothing changed. Choosing
    /// nothing removes this environment's own task, and a task it could not remove is reported and
    /// left. Either way the task is changed first and the document second; a document that could
    /// not be written has the task put back as it was: a task registered here removed, one
    /// repaired or removed here registered again from what it was.
    pub fn change(
        environment: &EnvironmentPaths,
        startup: Option<ControllerStartup>,
        change: &Change,
        permit: &Permit<'_>,
    ) -> Result<TaskChanged> {
        let program = super::daemon_program()?;
        let definition = definition(environment, &program)?;
        let environment_id = environment.environment_id();
        let standalone = startup == Some(ControllerStartup::Standalone);
        if standalone && !program.is_file() {
            return Err(CliError::Usage(shown!(
                "the standalone start runs the control daemon at {}, and there is none there; \
                 nothing was changed",
                Shown::root(&program)
            )));
        }
        // Held until the document is written or the task is put back, so another environment
        // whose task shares the name cannot change it in between.
        let registration = supervision::windows::registration(&definition)
            .map_err(|error| refused(&error, environment_id))?;
        let changed = if standalone {
            let change = registration
                .set_up()
                .map_err(|error| refused(&error, environment_id))?;
            TaskChanged { change, left: None }
        } else {
            match registration.clear() {
                Ok(change) => TaskChanged { change, left: None },
                Err(error) => TaskChanged {
                    change: TaskChange::Unchanged,
                    left: Some(error),
                },
            }
        };
        let prior = super::Chosen::read(environment).controller;
        if let Err(error) = crate::doctor::configuration::apply(environment, change, permit) {
            return Err(put_back(
                environment,
                &registration,
                &changed.change,
                (prior, permit),
                &error,
            ));
        }
        Ok(changed)
    }

    /// The failure of a change to the environment's task, which says whether the task is as it
    /// was.
    fn refused(error: &TaskError, environment_id: kr_protocol::ids::EnvironmentId) -> CliError {
        let said = task::error(error, environment_id);
        match error {
            TaskError::Locked(_) => {
                CliError::HostUnavailable(shown!("{}; nothing was changed", said))
            }
            _ if error.changed_nothing() => {
                CliError::Usage(shown!("{}; nothing was changed", said))
            }
            _ => CliError::HostUnavailable(said),
        }
    }

    /// The failure of a document write, with the task put back as it was, or what could not be.
    ///
    /// The prior choice is written back where the failed write left another one, and the task is
    /// put back under the registration the change was made under, which is still held.
    fn put_back(
        environment: &EnvironmentPaths,
        registration: &Registration<'_>,
        change: &TaskChange,
        (prior, permit): (Option<ControllerStartup>, &Permit<'_>),
        error: &CliError,
    ) -> CliError {
        let environment_id = environment.environment_id();
        let choice = super::restore_choice(environment, prior, permit);
        match registration.undo(change) {
            Ok(()) => CliError::Usage(shown!(
                "{}; the scheduled task {} is as it was, and {}",
                *error,
                task::name(environment_id),
                choice
            )),
            Err(undone) => CliError::HostUnavailable(shown!(
                "{}; the scheduled task could not be put back as it was: {}; {}",
                *error,
                task::error(&undone, environment_id),
                choice
            )),
        }
    }

    /// Whether the environment's task is this installation's own, as it registers it.
    pub fn check(environment: &EnvironmentPaths) -> std::result::Result<(), Shown> {
        let environment_id = environment.environment_id();
        let name = task::name(environment_id);
        let program = super::daemon_program().map_err(|error| error.said())?;
        let definition = definition(environment, &program).map_err(|error| error.said())?;
        match supervision::windows::standing(&definition) {
            Ok(Standing::Owned(differences)) if differences.is_empty() => Ok(()),
            Ok(Standing::Owned(differences)) => Err(shown!(
                "the scheduled task {} is not the one this installation registers: {}; {} to \
                 repair it",
                name,
                task::differences(&differences),
                task::SETUP_ACTION
            )),
            Ok(Standing::Absent) => Err(shown!(
                "the scheduled task {} is not registered; {}",
                name,
                task::SETUP_ACTION
            )),
            Ok(Standing::Foreign(foreign)) => Err(shown!(
                "a task named {} is registered that is not this environment's own: {}",
                name,
                task::foreign(&foreign.reason)
            )),
            Err(error) => Err(task::error(&error, environment_id)),
        }
    }

    /// Reads what the environment's task is, for `kr host startup` and `kr doctor`.
    ///
    /// Reported where the standalone start is chosen, and otherwise only where this environment's
    /// own task is still registered, which nothing then uses.
    pub fn report(environment: &EnvironmentPaths, selected: bool) -> Option<task::Report> {
        let program = super::daemon_program().ok()?;
        let definition = definition(environment, &program).ok()?;
        let standing = supervision::windows::standing(&definition);
        if !selected && !matches!(standing, Ok(Standing::Owned(_))) {
            return None;
        }
        let last_result = match standing {
            Ok(Standing::Owned(_)) => supervision::windows::last_result(&definition).ok(),
            _ => None,
        };
        Some(task::Report {
            environment_id: environment.environment_id(),
            standing,
            program_present: program.is_file(),
            session: kr_ipc::starter::current_session().ok(),
            last_result,
        })
    }

    /// Whether the Task Scheduler confirmed the run it was asked for.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Run {
        /// It answered that it had been asked to run the task.
        Confirmed,
        /// It could not be asked, refused, or did not answer in time: whether the task ran is not
        /// known.
        Unconfirmed,
    }

    /// A request left for the environment's starter, and the task run that is to take it.
    #[derive(Debug)]
    pub struct Asked {
        /// The request the starter takes.
        pub request: Uuid,
        /// The login session this command runs in, when it could be read.
        pub session: Option<u32>,
        /// What the Task Scheduler said of the run.
        pub run: Run,
    }

    /// What the Task Scheduler said of the run, as a failure begins.
    pub(super) fn run_said(run: Run, environment_id: kr_protocol::ids::EnvironmentId) -> Shown {
        match run {
            Run::Confirmed => shown!(
                "the Task Scheduler was asked to run the scheduled task {} for environment {}",
                task::name(environment_id),
                environment_id
            ),
            Run::Unconfirmed => shown!(
                "the Task Scheduler did not confirm that it ran the scheduled task {} for \
                 environment {}",
                task::name(environment_id),
                environment_id
            ),
        }
    }

    /// Whether the environment's task is registered, is this environment's own and is the one this
    /// installation registers, which is what the start needs of it. The caller holds the
    /// environment's service lock.
    fn check_standing(environment: &EnvironmentPaths, definition: &TaskDefinition) -> Result<()> {
        let environment_id = environment.environment_id();
        let name = task::name(environment_id);
        match supervision::windows::standing(definition) {
            Ok(Standing::Owned(differences)) if differences.is_empty() => {}
            Ok(Standing::Owned(differences)) => {
                return Err(CliError::HostUnavailable(shown!(
                    "startup.controller is standalone and the scheduled task {} is not the one \
                     this installation registers: {}; {} to repair it",
                    name,
                    task::differences(&differences),
                    task::SETUP_ACTION
                )));
            }
            Ok(Standing::Absent) => {
                return Err(CliError::HostUnavailable(shown!(
                    "startup.controller is standalone and the scheduled task {} is not registered; \
                     {}",
                    name,
                    task::SETUP_ACTION
                )));
            }
            Ok(Standing::Foreign(foreign)) => {
                return Err(CliError::HostUnavailable(shown!(
                    "startup.controller is standalone and a task named {} is registered that is \
                     not this environment's own: {}; kr neither replaces nor removes it, so remove \
                     it with schtasks /Delete /TN {}, then {}",
                    name,
                    task::foreign(&foreign.reason),
                    name,
                    task::SETUP_ACTION
                )));
            }
            Err(error) => {
                return Err(CliError::HostUnavailable(task::error(
                    &error,
                    environment_id,
                )));
            }
        }
        Ok(())
    }

    /// The check that the start makes of the task, made by `kr host restart` before it stops
    /// anything: the environment's service lock is held for the check and given up at once.
    pub fn check_the_task(environment: &EnvironmentPaths, program: &Path) -> Result<()> {
        let definition = definition(environment, program)?;
        let held = crate::service_manager::lock(environment)?;
        let checked = check_standing(environment, &definition);
        drop(held);
        checked
    }

    /// Checks the environment's task, leaves a request to start the daemon for its starter, and
    /// runs it, all under the environment's lock, which is let go before the command waits.
    ///
    /// The request lapses at `deadline`, when the command stops waiting: a starter that looks at
    /// it later starts nothing for it. A run the Task Scheduler does not confirm has the request
    /// withdrawn at once; when a starter took it first, or the withdrawal fails, the command waits
    /// as for a run that was confirmed, and says afterwards that this one was not.
    pub fn ask(
        environment: &EnvironmentPaths,
        program: &Path,
        deadline: std::time::Instant,
        bound: Duration,
    ) -> Result<Asked> {
        let definition = definition(environment, program)?;
        let environment_id = environment.environment_id();
        let name = task::name(environment_id);
        let held = crate::service_manager::lock(environment)?;
        check_standing(environment, &definition)?;
        let boot = kr_ipc::identity::boot_identity().map_err(CliError::Ipc)?;
        let request = kr_ipc::new_uuid();
        // The continuous clock is read before what is left of the wait is measured, so the time
        // between the two readings shortens the request's life rather than lengthening it.
        let now = kr_ipc::clock::boot_elapsed_ms();
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        let Some(lapses) = kr_ipc::clock::transferred_deadline(now, left) else {
            return Err(CliError::Unfinished {
                code: kr_protocol::error::ErrorCode::EnvironmentUnavailable,
                message: shown!(
                    "checking the scheduled task {} for environment {} took the {} seconds kr new \
                     waits for the control daemon, so no request was left for its starter and \
                     the task was not run",
                    name,
                    environment_id,
                    bound.as_secs()
                ),
            });
        };
        if let Err(error) = kr_ipc::starter::leave_claim(
            environment,
            &kr_ipc::starter::StartClaim {
                request,
                boot,
                deadline_boot_ms: lapses,
            },
        ) {
            // A claim can be published and its directory then fail to flush: it is withdrawn, so
            // nothing acts on a request this command gave up before running anything.
            let _ = kr_ipc::starter::withdraw_claim(environment, request);
            return Err(CliError::Ipc(error));
        }
        let run = match supervision::windows::run(&definition) {
            Ok(()) => Run::Confirmed,
            Err(failure) => {
                // A run can fail after the Task Scheduler began it, and another command's run can
                // have a starter take this request: only a request withdrawn before any starter
                // took it has nothing started for it. Whether the task ran stays unknown.
                if let Ok(Withdrawal::Withdrawn) =
                    kr_ipc::starter::withdraw_claim(environment, request)
                {
                    let asked = match failure {
                        supervision::RunFailure::NotRun(_) => {
                            Shown::said("could not be asked to run")
                        }
                        supervision::RunFailure::Failed(_) => {
                            Shown::said("did not confirm that it ran")
                        }
                    };
                    return Err(CliError::Unfinished {
                        code: kr_protocol::error::ErrorCode::EnvironmentUnavailable,
                        message: shown!(
                            "the Task Scheduler {} the scheduled task {} for environment {}, and \
                             the request this command left for its starter was withdrawn, so no \
                             control daemon was started for it; schtasks /Query /TN {} shows what \
                             it holds",
                            asked,
                            name,
                            environment_id,
                            name
                        ),
                    });
                }
                Run::Unconfirmed
            }
        };
        drop(held);
        Ok(Asked {
            request,
            session: kr_ipc::starter::current_session().ok(),
            run,
        })
    }

    /// The failure of a start no daemon answered by the time the command stopped waiting.
    ///
    /// The request is withdrawn first, so what the failure says of it holds: a request no starter
    /// took can no longer be taken, and nothing is started for it. One a starter took says only
    /// that: a lapsed request is taken too, and a start can fail once it was admitted.
    pub fn unanswered(
        environment: &EnvironmentPaths,
        asked: &Asked,
        bound: Duration,
        last: &Shown,
        log: &super::Log,
        launched: &super::Launching,
    ) -> CliError {
        let environment_id = environment.environment_id();
        let name = task::name(environment_id);
        let said = log.said(
            "its log holds nothing since the request was left",
            super::Expect {
                environment,
                daemon: None,
            },
        );
        match kr_ipc::starter::withdraw_claim(environment, asked.request) {
            // The request is withdrawn and no starter took it: no daemon was started for it, so
            // none may still start.
            Ok(Withdrawal::Withdrawn) => {
                launched.request_withdrawn();
                not_taken(environment, bound, asked)
            }
            Ok(Withdrawal::Taken) => super::unanswered(shown!(
                "the starter of this user's scheduled task {} took the request to start the \
                 control daemon for environment {}, and no daemon answered within {} seconds: {}; \
                 {}; what the daemon writes is in {}",
                name,
                environment_id,
                bound.as_secs(),
                *last,
                said,
                Shown::root(&log.path)
            )),
            Err(error) => super::unanswered(shown!(
                "{}, and no control daemon answered within {} seconds: {}; whether its starter \
                 took the request cannot be told: {}; {}; what the daemon writes is in {}",
                run_said(asked.run, environment_id),
                bound.as_secs(),
                *last,
                Shown::ipc(&error),
                said,
                Shown::root(&log.path)
            )),
        }
    }

    /// The failure of a start that stopped waiting because the log's last line is a refused bind.
    ///
    /// The request is withdrawn first, so what the failure says of it holds, and no bound is in the
    /// words: the start did not wait one out. A request no starter took is recorded in `launched`
    /// as withdrawn, as [`unanswered`] records it.
    pub fn stopped(
        environment: &EnvironmentPaths,
        asked: &Asked,
        line: &kr_ipc::listen::ListenLine,
        log: &super::Log,
        launched: &super::Launching,
    ) -> CliError {
        let environment_id = environment.environment_id();
        let reports = super::listen_report(line, environment);
        match kr_ipc::starter::withdraw_claim(environment, asked.request) {
            Ok(Withdrawal::Withdrawn) => {
                launched.request_withdrawn();
                super::unanswered(shown!(
                    "{}, and its starter did not take the request to start the control daemon, so \
                     the request was withdrawn; the log reports that a daemon for this environment \
                     could not listen on its {} endpoint {}; what the daemon writes is in {}",
                    run_said(asked.run, environment_id),
                    line.role.word(),
                    super::listen_said(line, environment),
                    Shown::root(&log.path)
                ))
            }
            Ok(Withdrawal::Taken) => super::unanswered(shown!(
                "the starter of this user's scheduled task {} took the request to start the \
                 control daemon for environment {}, and the daemon did not answer; {}; what the \
                 daemon writes is in {}",
                task::name(environment_id),
                environment_id,
                reports,
                Shown::root(&log.path)
            )),
            Err(error) => super::unanswered(shown!(
                "{}, and no control daemon answered: {}; whether its starter took the request \
                 cannot be told: {}; what the daemon writes is in {}",
                run_said(asked.run, environment_id),
                reports,
                Shown::ipc(&error),
                Shown::root(&log.path)
            )),
        }
    }

    /// The failure of a start whose request no starter took, and which was withdrawn. After a run
    /// the Task Scheduler confirmed, that is a task it did not start, which it does only in a
    /// session where the user is signed in; after one it did not confirm, the run is what failed.
    fn not_taken(environment: &EnvironmentPaths, bound: Duration, asked: &Asked) -> CliError {
        let environment_id = environment.environment_id();
        let name = task::name(environment_id);
        let untaken = shown!(
            "{}, and its starter did not take the request to start the control daemon within {} \
             seconds, so the request was withdrawn and no daemon was started for it",
            run_said(asked.run, environment_id),
            bound.as_secs()
        );
        if asked.run == Run::Unconfirmed {
            return CliError::Unfinished {
                code: kr_protocol::error::ErrorCode::EnvironmentUnavailable,
                message: shown!(
                    "{}; schtasks /Query /TN {} shows what it holds",
                    untaken,
                    name
                ),
            };
        }
        let program = super::daemon_program().ok();
        let last = program
            .and_then(|program| definition(environment, &program).ok())
            .and_then(|definition| supervision::windows::last_result(&definition).ok())
            .map_or_else(
                || Shown::said("its last result cannot be read"),
                task::last_result,
            );
        let here = match asked.session {
            Some(0) => {
                Shown::said("; this command runs in no interactive session (login session 0)")
            }
            Some(session) => shown!("; this command runs in login session {}", session),
            None => Shown::said(""),
        };
        CliError::Unfinished {
            code: kr_protocol::error::ErrorCode::EnvironmentUnavailable,
            message: shown!(
                "{}: the task starts it only in a session where you are signed in{}; sign in to \
                 this computer, at its console or over remote desktop, and run kr new again ({}, \
                 for all of the task's runs)",
                untaken,
                here,
                last
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// KR-REQ-07.12: only an endpoint nothing listens on is one a daemon may be started for.
    #[test]
    fn a_daemon_is_started_only_where_nothing_listens() {
        for kind in [
            std::io::ErrorKind::NotFound,
            std::io::ErrorKind::ConnectionRefused,
        ] {
            assert!(nothing_listening(&kr_ipc::IpcError::socket(
                "connect",
                std::io::Error::from(kind)
            )));
        }
        assert!(!nothing_listening(&kr_ipc::IpcError::socket(
            "connect",
            std::io::Error::from(std::io::ErrorKind::PermissionDenied)
        )));
        assert!(!nothing_listening(&kr_ipc::IpcError::PeerClosed));
    }

    /// KR-REQ-07.13: an environment that chooses nothing is told the setup action, which names every
    /// way a daemon comes to run: started by hand, by the service manager once the service start is
    /// chosen, or by `kr new` once the standalone start is chosen.
    #[test]
    fn an_environment_that_chooses_nothing_is_told_both_ways_to_set_up() {
        let host = kr_ipc::testing::TempHost::create();
        let chosen = Chosen::read(&host.environment());
        assert_eq!(chosen.controller, None);
        assert_eq!(chosen.state, DocumentState::Absent);
        let action = chosen.setup_action();
        assert!(
            action
                .as_str()
                .contains("start the control daemon, kr-controller"),
            "{action}"
        );
        #[cfg(unix)]
        assert!(
            action.as_str().contains("kr host startup --set service")
                && action.as_str().contains("kr host startup --set standalone"),
            "{action}"
        );
        #[cfg(windows)]
        assert!(
            action.as_str().contains("kr host startup --set standalone")
                && !action.as_str().contains("--set service"),
            "the one start this platform has: {action}"
        );

        kr_ipc::paths::write_owner_only_file(
            &crate::doctor::configuration::document_path(&host.environment()),
            br#"{"version": 1, "startup": {"controller": "elsewhere"}}"#,
        )
        .expect("writes a document this build does not read");
        let unusable = Chosen::read(&host.environment());
        assert_eq!(unusable.controller, None);
        assert_eq!(unusable.state, DocumentState::Invalid);
        // Starting a daemon does not help: the way out is the document.
        assert!(
            unusable
                .setup_action()
                .as_str()
                .contains("rewrite the document so that it is valid against its schema"),
            "{}",
            unusable.setup_action()
        );
    }

    /// KR-REQ-07.12: what `kr new` says it started names the start, and the service manager that
    /// started the daemon under the service start.
    #[test]
    fn what_kr_new_started_names_the_start_and_the_manager() {
        let environment = kr_protocol::ids::EnvironmentId::new(kr_ipc::new_uuid());
        let standalone = Started {
            pid: Some(4242),
            start: ControllerStartup::Standalone,
            manager: None,
        };
        assert_eq!(
            standalone.describe(environment).as_str(),
            format!(
                "started the control daemon for environment {environment} (process 4242) under \
                 the standalone start"
            )
        );
        let service = Started {
            pid: None,
            start: ControllerStartup::Service,
            manager: Some(service_manager::Manager::Systemd),
        };
        assert_eq!(
            service.describe(environment).as_str(),
            format!(
                "systemd started the control daemon for environment {environment} under the \
                 service start"
            )
        );
    }

    /// KR-REQ-07.12: the standalone start serves this installation's own environment and no other,
    /// and refuses another one with what to do about it rather than starting a daemon that would
    /// serve somewhere else.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_standalone_start_serves_this_installations_own_environment_only() {
        let host = kr_ipc::testing::TempHost::create();
        let other = kr_protocol::ids::EnvironmentId::new(kr_ipc::new_uuid());
        let paths = host.paths().environment(other);
        paths.create().expect("a second environment on this host");
        kr_ipc::paths::write_owner_only_file(
            &crate::doctor::configuration::document_path(&paths),
            br#"{"version": 1, "revision": 1, "startup": {"controller": "standalone"}}"#,
        )
        .expect("chooses the standalone start there");
        let Err(refused) = open_or_start(
            host.paths(),
            &KnownEnvironment {
                environment_id: other,
                paths,
            },
        )
        .await
        else {
            panic!("no daemon serves another environment");
        };
        assert_eq!(refused.code().as_str(), "HOST_NOT_CONFIGURED");
        let message = refused.to_string();
        assert!(
            message.contains(&format!(
                "the standalone start serves this installation's own environment, {}, and no other",
                host.environment_id()
            )),
            "{message}"
        );
        assert!(
            !host
                .paths()
                .environment(other)
                .state_dir()
                .join(LOG_FILE)
                .exists(),
            "and nothing was started for it"
        );
    }

    /// What a start says of a manager whose start command gave no daemon: that it did not start one
    /// where the command was not run, and only that it was asked and gave no answer where it ran and
    /// did not answer within its bound, since the daemon may still start.
    #[cfg(unix)]
    #[test]
    fn a_manager_that_was_asked_and_gave_no_answer_is_not_said_to_have_started_none() {
        let id = kr_ipc::testing::TempHost::create().environment_id();
        let why = Shown::said("`systemctl --user start x` did not answer within 30 seconds");
        assert_eq!(
            manager_gave_no_start(id, &why, true).to_string(),
            format!(
                "the service manager was asked to start the control daemon for environment {id} \
                 and gave no answer: `systemctl --user start x` did not answer within 30 seconds"
            )
        );
        let why = Shown::said("`systemctl --user start x` ended with status 1");
        assert_eq!(
            manager_gave_no_start(id, &why, false).to_string(),
            format!(
                "the service manager did not start the control daemon for environment {id}: \
                 `systemctl --user start x` ended with status 1"
            )
        );
    }

    /// A start command that ran made the request through the manager, whatever it then gave: the
    /// record holds the manager's start with no process number, and the requested daemon may still
    /// start. Nothing that kr read clears it, a process that ended under a unit that is not started
    /// again included. A start command that was not run, or a setup that is refused, sets nothing.
    #[cfg(unix)]
    #[test]
    fn only_a_start_command_that_ran_makes_a_start_that_may_still_start() {
        let not_asked = Launching::default();
        for refusal in [
            service_manager::Refusal::Failed(Shown::said("the manager could not be asked")),
            service_manager::Refusal::NotSetUp(Shown::said("the definition is not as written")),
        ] {
            let kept = asked_and_unanswered(refusal, service_manager::Manager::Systemd, &not_asked);
            assert!(!kept.may_still_start());
            assert!(
                not_asked.made().is_none() && !not_asked.may_still_start(),
                "{kept:?}"
            );
        }
        for manager in [
            service_manager::Manager::Launchd,
            service_manager::Manager::Systemd,
        ] {
            let why = || Shown::said("the start command");
            for refusal in [
                service_manager::Refusal::NoAnswer(why()),
                service_manager::Refusal::Unread(why()),
                service_manager::Refusal::Refused {
                    why: why(),
                    evidence: service_manager::Evidence::NotShown,
                },
                service_manager::Refusal::Refused {
                    why: why(),
                    evidence: service_manager::Evidence::NoNewStart,
                },
                service_manager::Refusal::Refused {
                    why: why(),
                    evidence: service_manager::Evidence::NewProcess(4242),
                },
            ] {
                let launched = Launching::default();
                let kept = asked_and_unanswered(refusal, manager, &launched);
                assert_eq!(
                    launched.made(),
                    Some(Started {
                        pid: None,
                        start: ControllerStartup::Service,
                        manager: Some(manager),
                    }),
                    "the start that was asked for is the manager's, with no process: {kept:?}"
                );
                assert!(launched.may_still_start(), "{kept:?}");
                assert_eq!(launched.ask(), None, "{kept:?}");
            }
        }
    }

    /// The sentence of a start command that failed is its failure and one clause of what the
    /// manager's record showed: a new process (with the library clause where the log holds the
    /// process's library line), no new process, or nothing shown. It has no full stop, and it
    /// never says that the daemon did not start or that kr started it.
    #[cfg(unix)]
    #[test]
    fn a_failed_start_command_is_said_with_one_clause_of_what_the_manager_shows() {
        let id = kr_ipc::testing::TempHost::create().environment_id();
        let why = Shown::said("`systemctl --user start x` ended with exit status: 1");
        let log = std::path::Path::new("/state/kr-controller.log");
        let head = format!(
            "the service manager's start command for environment {id} failed: `systemctl --user \
             start x` ended with exit status: 1"
        );
        let said =
            |evidence, library| start_command_failed(id, &why, evidence, library).to_string();
        assert_eq!(
            said(service_manager::Evidence::NewProcess(4242), None),
            format!(
                "{head}; the manager recorded a new process for the daemon's unit (process 4242)"
            )
        );
        assert_eq!(
            said(service_manager::Evidence::NewProcess(4242), Some(log)),
            format!(
                "{head}; the manager recorded a new process for the daemon's unit (process 4242); \
                 process 4242 wrote into the daemon's log, {}, that its security library did not \
                 start",
                Shown::root(log)
            )
        );
        assert_eq!(
            said(service_manager::Evidence::NoNewStart, None),
            format!("{head}; the manager's record shows no new process for the daemon's unit")
        );
        assert_eq!(
            said(service_manager::Evidence::NotShown, None),
            format!(
                "{head}; what the manager holds does not show whether it started the daemon for \
                 this request"
            )
        );
        for evidence in [
            service_manager::Evidence::NewProcess(4242),
            service_manager::Evidence::NoNewStart,
            service_manager::Evidence::NotShown,
        ] {
            let text = said(evidence, Some(log));
            assert!(!text.ends_with('.'), "{text}");
            assert!(!text.contains("did not start the control daemon"), "{text}");
            assert!(!text.contains("started the control daemon"), "{text}");
        }
    }

    /// The library clause says what the process wrote into the daemon's log and where the log is,
    /// and it draws no conclusion of its own and has no full stop.
    #[cfg(unix)]
    #[test]
    fn the_library_clause_says_what_the_process_wrote_and_where_the_log_is() {
        let log = std::path::Path::new("/state/kr-controller.log");
        assert_eq!(
            library_clause(4242, log).to_string(),
            format!(
                "process 4242 wrote into the daemon's log, {}, that its security library did not \
                 start",
                Shown::root(log)
            )
        );
    }

    /// A start command that ran and gave no answer that kr could read is said to have run and to
    /// have given no answer that could be read: it does not say that the manager was asked.
    #[cfg(unix)]
    #[test]
    fn an_unread_start_command_is_said_to_have_run_and_given_no_answer_that_could_be_read() {
        let id = kr_ipc::testing::TempHost::create().environment_id();
        let why = Shown::said("`systemctl --user start x`: its answer could not be read: broken");
        assert_eq!(
            start_command_unread(id, &why).to_string(),
            format!(
                "the service manager's start command for environment {id} ran and gave no answer \
                 that kr could read: `systemctl --user start x`: its answer could not be read: \
                 broken"
            )
        );
    }

    /// Where a failure gives its ask apart, a command that prints the failure without a frame says
    /// the sentence, one full stop and the ask once; a failure that gives none is left as it is.
    #[cfg(unix)]
    #[test]
    fn the_ask_of_a_failed_start_follows_its_sentence_once() {
        let failure = || CliError::Unfinished {
            code: kr_protocol::error::ErrorCode::EnvironmentUnavailable,
            message: Shown::said("the start failed"),
        };
        let none = Launching::default();
        let CliError::Unfinished { message, .. } = none.with_ask(failure()) else {
            panic!("the failure keeps its kind");
        };
        assert_eq!(message.as_str(), "the start failed");
        let asking = Launching::default();
        asking.ask_follows("You can run the command again.");
        assert_eq!(asking.ask(), Some("You can run the command again."));
        let CliError::Unfinished { message, .. } = asking.with_ask(failure()) else {
            panic!("the failure keeps its kind");
        };
        assert_eq!(
            message.as_str(),
            "the start failed. You can run the command again."
        );
    }

    /// Something that accepts connections on an environment's endpoint and never says hello.
    #[cfg(unix)]
    struct Silent {
        accepting: tokio::task::JoinHandle<()>,
    }

    #[cfg(unix)]
    impl Silent {
        fn listen(endpoint: &kr_ipc::paths::Endpoint) -> Self {
            let listener = kr_ipc::endpoint::Listener::bind(endpoint).expect("binds the endpoint");
            Self {
                accepting: tokio::spawn(async move {
                    let mut held = Vec::new();
                    while let Ok(accepted) = listener.accept().await {
                        held.push(accepted);
                    }
                }),
            }
        }
    }

    #[cfg(unix)]
    impl Drop for Silent {
        fn drop(&mut self) {
            self.accepting.abort();
        }
    }

    /// KR-REQ-07.12: a daemon that accepts the connection and never answers is waited for no
    /// longer than the bound, both when it is first tried and while a start waits for an answer.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn an_endpoint_that_never_answers_is_waited_for_no_longer_than_the_bound() {
        let host = kr_ipc::testing::TempHost::create();
        let endpoint = host
            .environment()
            .controller_endpoint()
            .expect("an endpoint");
        let _silent = Silent::listen(&endpoint);

        let started = tokio::time::Instant::now();
        assert!(matches!(
            reach(&endpoint, Duration::from_millis(300), &[]).await,
            Reached::Silent
        ));
        let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
        let mut attempts = 0;
        let waited = answered_by(&endpoint, deadline, &[], &unseen, || {
            attempts += 1;
            Step::<()>::Continue
        })
        .await
        .map(|_| ())
        .expect_err("nothing answers");
        let Waited::Deadline(last) = waited else {
            panic!("the deadline ended the wait");
        };
        assert!(last.as_str().contains("did not answer"), "{last}");
        assert!(attempts >= 1);
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "both waits ended at their bounds: {:?}",
            started.elapsed()
        );
    }

    /// KR-REQ-07.12: each attempt of a start is told to the reader of the record as it begins and as
    /// it ends, with what it gave where no daemon answered. Nothing listens for the first attempts, and
    /// something that accepts the connection and never says hello listens for the last.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn each_attempt_of_a_start_is_told_as_it_begins_and_as_it_ends() {
        let host = kr_ipc::testing::TempHost::create();
        let endpoint = host
            .environment()
            .controller_endpoint()
            .expect("an endpoint");
        let told = std::sync::Mutex::new(Vec::new());
        let seen = |sight| told.lock().expect("the sights").push(sight);
        let late = endpoint.clone();
        let binding = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(400)).await;
            Silent::listen(&late)
        });
        let deadline = tokio::time::Instant::now() + Duration::from_millis(1500);
        answered_by(&endpoint, deadline, &[], &seen, || Step::<()>::Continue)
            .await
            .map(|_| ())
            .expect_err("nothing answers");
        let _silent = binding.await.expect("the listener was bound");
        let told = told.into_inner().expect("the sights");
        assert!(told.len() >= 4, "{told:?}");
        assert!(
            told.chunks(2)
                .all(|pair| matches!(pair, [Sight::Began, Sight::Gave(_)])),
            "each attempt is told as it begins and then as it ends: {told:?}"
        );
        assert_eq!(told[1], Sight::Gave(Gave::NothingListens), "{told:?}");
        assert_eq!(
            told[told.len() - 1],
            Sight::Gave(Gave::NothingInTime),
            "{told:?}"
        );
    }

    /// KR-REQ-07.12: a wait that is stopped while its attempt is pending returns what stopped it
    /// and tells that attempt as begun and no more: nothing of it came.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_wait_stopped_while_an_attempt_is_pending_tells_the_attempt_as_begun_and_no_more() {
        let host = kr_ipc::testing::TempHost::create();
        let endpoint = host
            .environment()
            .controller_endpoint()
            .expect("an endpoint");
        let _silent = Silent::listen(&endpoint);
        let told = std::sync::Mutex::new(Vec::new());
        let seen = |sight| told.lock().expect("the sights").push(sight);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        let waited = answered_by(&endpoint, deadline, &[], &seen, || Step::Stop("it ended"))
            .await
            .map(|_| ())
            .expect_err("the check stops the wait");
        assert!(matches!(waited, Waited::Stopped("it ended")));
        assert_eq!(told.into_inner().expect("the sights"), [Sight::Began]);
    }

    /// KR-REQ-07.12: the last look after a stopped wait is told like an attempt of the start: that
    /// it began, and what it gave where no daemon answered.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn the_last_look_after_a_stop_is_told_as_an_attempt_of_the_start() {
        let host = kr_ipc::testing::TempHost::create();
        let endpoint = host
            .environment()
            .controller_endpoint()
            .expect("an endpoint");
        let told = std::sync::Mutex::new(Vec::new());
        let seen = |sight| told.lock().expect("the sights").push(sight);
        assert!(last_look(&endpoint, &[], &seen).await.is_none());
        let _silent = Silent::listen(&endpoint);
        assert!(last_look(&endpoint, &[], &seen).await.is_none());
        assert_eq!(
            told.into_inner().expect("the sights"),
            [
                Sight::Began,
                Sight::Gave(Gave::NothingListens),
                Sight::Began,
                Sight::Gave(Gave::NothingInTime),
            ]
        );
    }

    /// KR-REQ-07.12: with the standalone start chosen, a daemon that is listening and does not
    /// answer is reported as the environment being unavailable, and nothing is started beside it.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn a_daemon_that_does_not_answer_is_reported_and_none_is_started_beside_it() {
        let host = kr_ipc::testing::TempHost::create();
        let environment = host.environment();
        kr_ipc::paths::write_owner_only_file(
            &crate::doctor::configuration::document_path(&environment),
            br#"{"version": 1, "revision": 1, "startup": {"controller": "standalone"}}"#,
        )
        .expect("chooses the standalone start");
        let _silent = Silent::listen(&environment.controller_endpoint().expect("an endpoint"));

        let Err(refused) = open_or_start_within(
            host.paths(),
            &KnownEnvironment {
                environment_id: host.environment_id(),
                paths: environment.clone(),
            },
            Bounds {
                answer: Duration::from_millis(300),
                start: Duration::from_secs(1),
            },
            &Launching::default(),
            &unseen,
        )
        .await
        else {
            panic!("nothing answered");
        };
        assert_eq!(refused.code().as_str(), "ENVIRONMENT_UNAVAILABLE");
        assert!(
            refused
                .to_string()
                .contains("accepted the connection and did not answer within 0.3 seconds"),
            "{refused}"
        );
        assert!(
            !environment.state_dir().join(LOG_FILE).exists(),
            "and no daemon was started beside it"
        );
    }

    /// A log whose part since the start began cannot be read is said to be unreadable, and never
    /// to hold nothing: the daemon may have written why it stopped there.
    #[test]
    fn a_log_that_cannot_be_read_is_said_to_be_unreadable() {
        let directory = tempfile::tempdir().expect("a directory");
        let path = directory.path().join(LOG_FILE);
        std::fs::write(&path, "kr-controller: why it stopped\n").expect("the daemon's line");
        // A handle through which the log's contents cannot be read: one that may only write, and
        // on Windows read the file's attributes, which is what taking its length needs there.
        let mut options = std::fs::OpenOptions::new();
        #[cfg(unix)]
        options.write(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt as _;

            /// Reading a file's attributes and writing its data, and not reading its data.
            const FILE_READ_ATTRIBUTES_AND_WRITE_DATA: u32 = 0x0080 | 0x0002;
            options.access_mode(FILE_READ_ATTRIBUTES_AND_WRITE_DATA);
        }
        let log = Log {
            file: options.open(&path).expect("opens the log"),
            path: path.clone(),
            from: 0,
            tail: LOG_TAIL,
        };
        let host = kr_ipc::testing::TempHost::create();
        let environment = host.environment();
        let said = log.said(
            "its log holds nothing since it started",
            Expect {
                environment: &environment,
                daemon: None,
            },
        );
        assert!(said.as_str().contains("could not be read"), "{said}");
        assert!(!said.as_str().contains("holds nothing"), "{said}");
    }

    /// The log is taken only when it is a regular file of this user's that nobody else can read
    /// or write, and a failure reads back the last line written since its start began.
    #[cfg(unix)]
    #[test]
    fn the_log_is_checked_and_read_from_where_this_start_began() {
        use std::os::unix::fs::PermissionsExt as _;

        let host = kr_ipc::testing::TempHost::create();
        let directory = host.environment().state_dir().to_path_buf();
        let log = directory.join(LOG_FILE);
        let opened = Log::open(&log).expect("opens a new log");
        assert_eq!(opened.from, 0);
        assert_eq!(
            opened.last_line().expect("reads"),
            None,
            "a start that wrote nothing"
        );
        drop(opened);
        std::fs::write(&log, "an earlier start\n").expect("an earlier start's line");
        let opened = Log::open(&log).expect("opens the log");
        assert_eq!(
            opened.last_line().expect("reads"),
            None,
            "which is not this start's"
        );
        std::fs::write(&log, "an earlier start\nthis start\nand its last word\n\n")
            .expect("this start's lines");
        assert_eq!(
            opened.last_line().expect("reads").as_deref(),
            Some("and its last word")
        );

        std::fs::set_permissions(&log, std::fs::Permissions::from_mode(0o644))
            .expect("widens the log");
        assert!(Log::open(&log).is_err(), "a log others can read is refused");

        let fifo = directory.join("fifo-log");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .expect("runs mkfifo");
        assert!(made.success());
        assert!(
            Log::open(&fifo).is_err(),
            "a FIFO is refused, and opening it does not wait"
        );

        let link = directory.join("linked-log");
        std::os::unix::fs::symlink(&log, &link).expect("links the log");
        assert!(Log::open(&link).is_err(), "a link is not followed");
    }

    /// The last line of a daemon's log is said only when it is the daemon's own refusal of an
    /// environment another daemon holds, which names that environment by its identifier. Any other
    /// line is replaced.
    #[cfg(unix)]
    #[test]
    fn a_daemons_last_line_is_said_only_when_it_is_its_own_refusal() {
        use crate::shown::marker::{MARKER, assert_unmarked};

        let environment = kr_protocol::ids::EnvironmentId::new(kr_ipc::new_uuid());
        let host = kr_ipc::testing::TempHost::create();
        let paths = host.environment();
        let expect = Expect {
            environment: &paths,
            daemon: Some(4242),
        };
        let held =
            format!("kr-controller: another control daemon already owns environment {environment}");
        assert_eq!(
            last_line_said(&held, expect).as_str(),
            format!("the last line its log holds since it started is: {held}")
        );
        for line in [
            MARKER.to_owned(),
            format!("kr-controller: {MARKER}"),
            format!("kr-controller: another control daemon already owns environment {MARKER}"),
            format!("{held} {MARKER}"),
        ] {
            let said = last_line_said(&line, expect);
            assert_eq!(
                said.as_str(),
                "its log holds a line since it started, which is not repeated here",
                "{line}"
            );
            assert_unmarked("a daemon's last line", &[said.into_string()]);
        }
    }

    /// KR-REQ-07.12: a listen line the daemon wrote for one of this environment's endpoints is said
    /// in this command's words, for every endpoint and every class, and only when it is exactly
    /// the grammar, names this environment's endpoint for its role and was written by the process
    /// this command started. The words of each class are the class's own: only a thing that is not
    /// a socket is told to be moved away without a check, a refusal that names a running listener
    /// never says to remove anything, and the endpoints that were still to be bound are named
    /// only after a refusal that shows nobody holds the one that failed.
    #[test]
    fn a_listen_line_for_this_environments_endpoint_is_said_in_the_clis_words() {
        use kr_ipc::listen::{ListenStep, ObjectKind};

        let host = kr_ipc::testing::TempHost::create();
        let environment = host.environment();
        let expect = Expect {
            environment: &environment,
            daemon: Some(4242),
        };
        let path = |role| {
            endpoint_of(&environment, role)
                .expect("an endpoint")
                .as_text()
        };
        // The words name a path as `Shown` says it: only the names it knows.
        let said_path = |role| Shown::host_path(std::path::Path::new(&path(role))).into_string();
        let refused_now = "its log holds a line since it started, which is not repeated here";
        let mut classes = vec![
            ListenRefusal::Held { pid: Some(4242) },
            ListenRefusal::Held { pid: None },
            ListenRefusal::LockHeld,
            ListenRefusal::Unanswered,
            ListenRefusal::NotRemoved { os: 13 },
            ListenRefusal::NameTaken,
            ListenRefusal::Other {
                operation: ListenStep::Bind,
                os: Some(13),
            },
            ListenRefusal::Other {
                operation: ListenStep::Probe,
                os: None,
            },
        ];
        for object in [
            ObjectKind::File,
            ObjectKind::Directory,
            ObjectKind::Link,
            ObjectKind::Other,
        ] {
            classes.push(ListenRefusal::NotASocket { object });
        }
        let written = |role, refusal: &ListenRefusal, path: String, daemon| {
            ListenLine {
                role,
                refusal: refusal.clone(),
                path,
                daemon,
            }
            .written("the daemon's own tail")
            .expect("a class the daemon writes")
        };

        for role in ListenRole::ALL {
            for refusal in &classes {
                let line = written(role, refusal, path(role), 4242);
                let said = last_line_said(&line, expect);
                let words = said.as_str();
                let begin = format!(
                    "its log reports that it could not listen on its {} endpoint {}: ",
                    role.word(),
                    said_path(role)
                );
                assert!(words.starts_with(&begin), "{role:?} {refusal:?}: {words}");
                assert!(
                    !words.contains("the daemon's own tail"),
                    "the daemon's tail is never repeated: {words}"
                );
                assert_eq!(
                    words.contains(TRY_AGAIN),
                    refusal.words().joiner.is_some(),
                    "{role:?} {refusal:?}: {words}"
                );
                assert_eq!(
                    words.contains("move it away") && !words.contains("move it away only"),
                    matches!(refusal, ListenRefusal::NotASocket { .. }),
                    "{role:?} {refusal:?}: {words}"
                );
                if matches!(
                    refusal,
                    ListenRefusal::Held { .. } | ListenRefusal::LockHeld | ListenRefusal::NameTaken
                ) {
                    assert!(!words.contains("remove"), "{refusal:?}: {words}");
                }
                assert_eq!(
                    words.contains("can be in the same state"),
                    matches!(refusal, ListenRefusal::Unanswered) && role != ListenRole::Transfer,
                    "{role:?} {refusal:?}: {words}"
                );
            }
        }

        // The clause names the endpoints bound after the failed one, and no other.
        let (rendezvous, control, transfer) = (
            path(ListenRole::Rendezvous),
            path(ListenRole::Control),
            path(ListenRole::Transfer),
        );
        let (shown_control, shown_transfer) = (
            said_path(ListenRole::Control),
            said_path(ListenRole::Transfer),
        );
        let unanswered = ListenRefusal::Unanswered;
        let after_the_first = last_line_said(
            &written(
                ListenRole::Rendezvous,
                &unanswered,
                rendezvous.clone(),
                4242,
            ),
            expect,
        );
        assert!(
            after_the_first.as_str().ends_with(&format!(
                "; its control endpoint {shown_control} and its transfer endpoint {shown_transfer} \
                 can be in the same state; look at them the same way before you run the command \
                 again"
            )),
            "{after_the_first}"
        );
        // The words of two endpoints that no configured root names can read alike (a pipe's
        // name is one placeholder), so each endpoint is counted by its role word.
        let rendezvous_endpoint = format!("its {} endpoint", ListenRole::Rendezvous.word());
        assert_eq!(
            after_the_first
                .as_str()
                .matches(&rendezvous_endpoint)
                .count(),
            1,
            "{after_the_first}"
        );
        #[cfg(unix)]
        assert_eq!(
            after_the_first
                .as_str()
                .matches(&said_path(ListenRole::Rendezvous))
                .count(),
            1,
            "{after_the_first}"
        );
        let after_the_second = last_line_said(
            &written(ListenRole::Control, &unanswered, control.clone(), 4242),
            expect,
        );
        assert!(
            after_the_second.as_str().ends_with(&format!(
                "; its transfer endpoint {shown_transfer} can be in the same state; look at it the \
                 same way before you run the command again"
            )),
            "{after_the_second}"
        );
        assert!(
            !after_the_second.as_str().contains(&rendezvous_endpoint),
            "{after_the_second}"
        );
        let after_the_last = last_line_said(
            &written(ListenRole::Transfer, &unanswered, transfer.clone(), 4242),
            expect,
        );
        assert!(
            after_the_last
                .as_str()
                .ends_with("move it away only if none does; then run the command again"),
            "{after_the_last}"
        );

        // A line that is not for this environment's endpoint, written by this command's process, is
        // not repeated, whatever else it says.
        let held = ListenRefusal::Held { pid: Some(7) };
        for line in [
            written(ListenRole::Control, &held, rendezvous.clone(), 4242),
            written(ListenRole::Rendezvous, &held, control.clone(), 4242),
            written(
                ListenRole::Control,
                &held,
                "/elsewhere/another/c.sock".to_owned(),
                4242,
            ),
            written(ListenRole::Control, &held, control.clone(), 4243),
            written(ListenRole::Control, &held, control.clone(), 4242)
                .replace("class=held", "class=held2"),
            written(ListenRole::Control, &held, control.clone(), 4242).replace("os=-", "os=5"),
        ] {
            assert_eq!(
                last_line_said(&line, expect).as_str(),
                refused_now,
                "{line}"
            );
        }
        // Where this command holds no process, the process is not compared.
        let anyone = Expect {
            environment: &environment,
            daemon: None,
        };
        let line = written(ListenRole::Control, &held, control.clone(), 4243);
        assert!(
            last_line_said(&line, anyone)
                .as_str()
                .starts_with("its log reports that it could not listen on its control endpoint"),
        );
        assert_eq!(last_line_said(&line, expect).as_str(), refused_now);
    }

    /// KR-REQ-07.12: the line the daemon's own bind function writes for a file where its control
    /// endpoint belongs is the one this command reads back, whatever the path's text.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_line_the_daemons_bind_writes_is_read_back_for_the_same_endpoint() {
        let host = kr_ipc::testing::TempHost::create();
        let environment = host.environment();
        let control = environment.controller_endpoint().expect("an endpoint");
        std::fs::write(control.as_path(), b"").expect("a file where the endpoint belongs");
        let failure = match kr_controller::local_endpoints::bind_local_endpoints(&environment) {
            Err(failure) => failure,
            Ok(_) => panic!("a file at the control endpoint is not bound over"),
        };
        let line = failure.line(4242);
        let expect = Expect {
            environment: &environment,
            daemon: Some(4242),
        };
        let listen = expect
            .listen_line(&line)
            .unwrap_or_else(|| panic!("the daemon's own line is taken: {line}"));
        assert_eq!(listen.role, ListenRole::Control);
        let said = last_line_said(&line, expect);
        assert!(
            said.as_str().starts_with(&format!(
                "its log reports that it could not listen on its control endpoint {}: it holds a file",
                Shown::host_path(control.as_path())
            )),
            "{said}"
        );
    }

    /// KR-REQ-07.12: the wait stops on the log's last line when it is a listen line this start can
    /// vouch for, for the process it started where it holds one, and on nothing else: a line another
    /// start's daemon wrote, a daemon's refusal of an environment another one holds and any other
    /// line keep it waiting, and the last line decides.
    #[cfg(unix)]
    #[test]
    fn the_wait_stops_at_a_verified_line_and_keeps_waiting_on_any_other() {
        use std::io::Write as _;

        let host = kr_ipc::testing::TempHost::create();
        let environment = host.environment();
        let path = environment.state_dir().join(LOG_FILE);
        let log = Log::open(&path).expect("opens the log");
        let append = |line: &str| {
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .expect("opens the log to append");
            writeln!(file, "{line}").expect("appends a line");
        };
        let listen = |daemon| {
            ListenLine {
                role: ListenRole::Control,
                refusal: ListenRefusal::Held { pid: Some(7) },
                path: environment
                    .controller_endpoint()
                    .expect("an endpoint")
                    .as_text(),
                daemon,
            }
            .written("a tail")
            .expect("a line the daemon writes")
        };
        let mine = Expect {
            environment: &environment,
            daemon: Some(4242),
        };
        let anyones = Expect {
            environment: &environment,
            daemon: None,
        };

        assert!(matches!(stop_on_last_line(&log, mine), Step::Continue));
        append("kr-controller: another control daemon already owns environment somewhere");
        assert!(matches!(stop_on_last_line(&log, mine), Step::Continue));
        append("a line a library wrote");
        assert!(matches!(stop_on_last_line(&log, anyones), Step::Continue));
        append(&listen(4243));
        assert!(
            matches!(stop_on_last_line(&log, mine), Step::Continue),
            "another process's line does not end this start's wait"
        );
        assert!(
            matches!(
                stop_on_last_line(&log, anyones),
                Step::Stop(Stopped::Listen(line)) if line.daemon == 4243
            ),
            "where there is no process to compare, the line does"
        );
        append(&listen(4242));
        assert!(matches!(
            stop_on_last_line(&log, mine),
            Step::Stop(Stopped::Listen(line)) if line.daemon == 4242
        ));
        append("a line a library wrote after it");
        assert!(
            matches!(stop_on_last_line(&log, mine), Step::Continue),
            "the last line decides"
        );
    }

    /// The first line a daemon writes when its security library did not start, as it words it for
    /// the host.
    #[cfg(unix)]
    const LIBRARY_SENTENCE: &str = "kr-controller: This copy of KalaReach cannot start its security library, so it did not run and changed nothing. You can start the host again; if this message comes back, get help at reach.kala.to/support.";

    /// The second.
    #[cfg(unix)]
    const LIBRARY_DETAIL: &str =
        "kr-controller: detail: libsodium could not initialise (sodium_init returned -1)";

    /// What process `daemon` writes when its security library did not start: three lines, the last
    /// of which is the one this command reads back.
    #[cfg(unix)]
    fn library_lines(daemon: u32) -> String {
        format!(
            "{LIBRARY_SENTENCE}\n{LIBRARY_DETAIL}\n{}\n",
            kr_ipc::listen::LibraryLine::written(daemon)
        )
    }

    /// Appends `text` to the log at `path`, as a daemon that holds it open for appending does.
    fn append_to(path: &std::path::Path, text: &str) {
        use std::io::Write as _;

        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(path)
            .expect("opens the log to append");
        file.write_all(text.as_bytes()).expect("appends");
    }

    /// The three lines a daemon writes for a library that did not start leave the line this command
    /// reads back last, and a wait stops on it only for the process it started: another process's
    /// line, a start that holds no process and a line that something wrote after it keep it
    /// waiting.
    #[cfg(unix)]
    #[test]
    fn the_wait_stops_at_the_library_line_of_the_process_it_started_and_at_no_other() {
        let host = kr_ipc::testing::TempHost::create();
        let environment = host.environment();
        let path = environment.state_dir().join(LOG_FILE);
        let log = Log::open(&path).expect("opens the log");
        let mine = Expect {
            environment: &environment,
            daemon: Some(4242),
        };
        let anyones = Expect {
            environment: &environment,
            daemon: None,
        };

        append_to(&path, &library_lines(4243));
        assert_eq!(
            log.last_line().expect("reads").as_deref(),
            Some("kr-controller: its security library did not start (process 4243)"),
            "the daemon's three lines end with the line this command reads back"
        );
        assert!(
            matches!(stop_on_last_line(&log, mine), Step::Continue),
            "another process's line does not end this start's wait"
        );
        assert!(
            matches!(stop_on_last_line(&log, anyones), Step::Continue),
            "a start that holds no process cannot say whose line it is"
        );
        append_to(&path, &library_lines(4242));
        assert!(
            matches!(stop_on_last_line(&log, mine), Step::Stop(Stopped::Library)),
            "the line of the process this start made ends its wait"
        );
        assert!(
            matches!(stop_on_last_line(&log, anyones), Step::Continue),
            "and still not a wait that holds no process"
        );
        append_to(&path, "a line a library wrote after it\n");
        assert!(
            matches!(stop_on_last_line(&log, mine), Step::Continue),
            "the last line decides"
        );
    }

    /// A library line that an earlier start left in the log stops nothing: a start reads only what
    /// was written since it began.
    #[cfg(unix)]
    #[test]
    fn a_library_line_from_before_this_start_stops_nothing() {
        let host = kr_ipc::testing::TempHost::create();
        let environment = host.environment();
        let path = environment.state_dir().join(LOG_FILE);
        // The log is made by the first open, so the earlier start's lines go into a log that this
        // user alone can read, as they would have.
        drop(Log::open(&path).expect("makes the log"));
        std::fs::write(&path, library_lines(4242)).expect("an earlier start's lines");
        let log = Log::open(&path).expect("opens the log");
        let mine = Expect {
            environment: &environment,
            daemon: Some(4242),
        };

        assert!(
            matches!(stop_on_last_line(&log, mine), Step::Continue),
            "a line written before this start began is not this start's"
        );
        append_to(&path, &library_lines(4242));
        assert!(
            matches!(stop_on_last_line(&log, mine), Step::Stop(Stopped::Library)),
            "the same line written since the start began is"
        );
    }

    /// What is not the daemon's library line, in the daemon's own words or another program's, keeps
    /// a wait going, and is not repeated after the bound.
    #[cfg(unix)]
    #[test]
    fn a_last_line_that_is_not_the_library_line_leaves_the_wait_as_it_is() {
        let host = kr_ipc::testing::TempHost::create();
        let environment = host.environment();
        let path = environment.state_dir().join(LOG_FILE);
        let log = Log::open(&path).expect("opens the log");
        let mine = Expect {
            environment: &environment,
            daemon: Some(4242),
        };
        let anyones = Expect {
            environment: &environment,
            daemon: None,
        };
        let marker = kr_ipc::listen::LibraryLine::written(4242);
        for line in [
            LIBRARY_SENTENCE.to_owned(),
            LIBRARY_DETAIL.to_owned(),
            "kr-worker: its security library did not start (process 4242)".to_owned(),
            format!("{marker} and then some"),
            format!("{marker} -- a tail"),
            "its security library did not start (process 4242)".to_owned(),
            "a line a library wrote".to_owned(),
        ] {
            append_to(&path, &format!("{line}\n"));
            for expect in [mine, anyones] {
                assert!(
                    matches!(stop_on_last_line(&log, expect), Step::Continue),
                    "{line}"
                );
                assert_eq!(
                    log.said("nothing", expect).as_str(),
                    "its log holds a line since it started, which is not repeated here",
                    "{line}"
                );
            }
        }
    }

    /// The library line is the whole of a line of the log: a space before it or after it, a tab, or a
    /// carriage return before the line's end make it another line, which keeps the wait going and is
    /// not said to be a record of a library that did not start. The same line written bare is the
    /// one that stops it.
    #[cfg(unix)]
    #[test]
    fn a_library_line_with_anything_before_or_after_it_stops_nothing() {
        let host = kr_ipc::testing::TempHost::create();
        let environment = host.environment();
        let path = environment.state_dir().join(LOG_FILE);
        let log = Log::open(&path).expect("opens the log");
        let mine = Expect {
            environment: &environment,
            daemon: Some(4242),
        };
        let marker = kr_ipc::listen::LibraryLine::written(4242);
        for line in [
            format!(" {marker}"),
            format!("{marker} "),
            format!("\t{marker}"),
            format!("{marker}\r"),
        ] {
            append_to(&path, &format!("{line}\n"));
            assert!(
                matches!(stop_on_last_line(&log, mine), Step::Continue),
                "{line:?}"
            );
            assert_eq!(
                log.said("nothing", mine).as_str(),
                "its log holds a line since it started, which is not repeated here",
                "{line:?}"
            );
        }
        append_to(&path, &format!("{marker}\n"));
        assert!(
            matches!(stop_on_last_line(&log, mine), Step::Stop(Stopped::Library)),
            "the same line written bare is the daemon's"
        );
    }

    /// A library line is a line once it has its end: until then the writer may be in the middle of it,
    /// and the wait goes on. The same bytes with their end are the line that stops it.
    #[cfg(unix)]
    #[test]
    fn a_library_line_without_its_line_end_stops_nothing_until_it_has_one() {
        let host = kr_ipc::testing::TempHost::create();
        let environment = host.environment();
        let path = environment.state_dir().join(LOG_FILE);
        let log = Log::open(&path).expect("opens the log");
        let mine = Expect {
            environment: &environment,
            daemon: Some(4242),
        };
        append_to(&path, &kr_ipc::listen::LibraryLine::written(4242));
        assert!(
            matches!(stop_on_last_line(&log, mine), Step::Continue),
            "a line that has not ended is not yet a line"
        );
        assert_eq!(
            log.said("nothing", mine).as_str(),
            "its log holds a line since it started, which is not repeated here"
        );
        append_to(&path, "\n");
        assert!(
            matches!(stop_on_last_line(&log, mine), Step::Stop(Stopped::Library)),
            "the line that has ended is the daemon's"
        );
    }

    /// A read that takes the end of the log takes only whole lines: where its first byte is inside a
    /// line, what it holds of that line is not a line, even when it reads as the library line. Where
    /// the first byte begins a line, the line is read.
    #[cfg(unix)]
    #[test]
    fn a_library_line_that_the_tail_begins_inside_of_is_not_a_line() {
        let host = kr_ipc::testing::TempHost::create();
        let environment = host.environment();
        let path = environment.state_dir().join(LOG_FILE);
        let mut log = Log::open(&path).expect("opens the log");
        let mine = Expect {
            environment: &environment,
            daemon: Some(4242),
        };
        let marker = kr_ipc::listen::LibraryLine::written(4242);
        log.tail = marker.len() as u64 + 1;
        append_to(&path, &format!("what came before {marker}\n"));
        assert!(
            matches!(stop_on_last_line(&log, mine), Step::Continue),
            "the tail begins where the library line's text does, inside a longer line"
        );
        assert_eq!(
            log.said("nothing", mine).as_str(),
            "its log holds a line since it started, which is not repeated here"
        );
        append_to(&path, &format!("{marker}\n"));
        assert!(
            matches!(stop_on_last_line(&log, mine), Step::Stop(Stopped::Library)),
            "the tail begins where a line does"
        );
    }

    /// After the bound, a library line that is not this start's, or that this start cannot vouch
    /// for, is said to be the log's last record, with no more than that: not whose it is and not
    /// what the daemon wrote with it.
    #[test]
    fn after_the_bound_a_library_line_that_may_not_be_this_starts_is_said_and_no_more() {
        let host = kr_ipc::testing::TempHost::create();
        let environment = host.environment();
        let path = environment.state_dir().join(LOG_FILE);
        let log = Log::open(&path).expect("opens the log");
        append_to(
            &path,
            &format!("{}\n", kr_ipc::listen::LibraryLine::written(4243)),
        );
        for daemon in [Some(4242), None] {
            let expect = Expect {
                environment: &environment,
                daemon,
            };
            assert_eq!(
                log.said("nothing", expect).as_str(),
                "the log ends with a record that a security library did not start; it may not be \
                 from this start",
                "{daemon:?}"
            );
        }
    }

    /// After the bound, the library line of the process this start made is said to be the log's last
    /// record with no doubt whose it is, and with no more words than the record: the number is this
    /// start's own. A start that holds no process cannot say that, and keeps the doubt.
    #[test]
    fn after_the_bound_a_library_line_of_this_starts_own_process_is_said_without_a_doubt() {
        let host = kr_ipc::testing::TempHost::create();
        let environment = host.environment();
        let path = environment.state_dir().join(LOG_FILE);
        let log = Log::open(&path).expect("opens the log");
        append_to(
            &path,
            &format!("{}\n", kr_ipc::listen::LibraryLine::written(4242)),
        );
        let mine = Expect {
            environment: &environment,
            daemon: Some(4242),
        };
        assert_eq!(
            log.said("nothing", mine).as_str(),
            "the log ends with a record that a security library did not start"
        );
        let anyones = Expect {
            environment: &environment,
            daemon: None,
        };
        assert_eq!(
            log.said("nothing", anyones).as_str(),
            "the log ends with a record that a security library did not start; it may not be \
             from this start"
        );
    }

    /// What a start says when its daemon wrote that its security library did not start: that the
    /// daemon did not start and why, in the library's own words for a command, where the daemon's log
    /// is and what a person can do.
    #[cfg(unix)]
    #[test]
    fn a_daemon_whose_library_did_not_start_is_said_with_its_cause_its_log_and_what_to_do() {
        let host = kr_ipc::testing::TempHost::create();
        let path = host.environment().state_dir().join(LOG_FILE);
        let log = Log::open(&path).expect("opens the log");
        assert_eq!(
            library_unstarted(&log).as_str(),
            format!(
                "the control daemon did not start: This copy of KalaReach cannot start its \
                 security library, so it did not run and changed nothing; what it writes is in \
                 {}. You can run the command again; if this message comes back, get help at \
                 reach.kala.to/support.",
                Shown::root(&log.path)
            )
        );
    }

    /// KR-REQ-07.12: a wait's one attempt is kept across the ticks that ask whether to go on: a
    /// pending attempt is ended by the tick that says stop and left unfinished, an attempt that
    /// finishes between ticks gives its answer, and no tick starts a second one. The clock is
    /// paused, so every tick falls at its own time and the counts do not depend on the scheduler.
    #[tokio::test(start_paused = true)]
    async fn a_pending_attempt_is_ended_by_the_tick_and_kept_when_the_tick_continues() {
        let tick = Duration::from_millis(20);

        // An attempt that would end by itself after twenty ticks: the third tick says stop, and
        // the wait ends there with the attempt unfinished.
        let mut asked = 0;
        let started = tokio::time::Instant::now();
        let ended = until_stopped(tick, tokio::time::sleep(tick * 20), &mut || {
            asked += 1;
            if asked < 3 {
                Step::Continue
            } else {
                Step::Stop("third")
            }
        })
        .await;
        assert_eq!(ended, Err("third"));
        assert_eq!(asked, 3, "asked at each tick the attempt stayed pending");
        assert_eq!(
            started.elapsed(),
            tick * 3,
            "the third tick ended it, not an earlier one"
        );

        let mut asked = 0;
        let mut begun = 0;
        let attempt = async {
            begun += 1;
            tokio::time::sleep(tick * 7 / 2).await;
            "answer"
        };
        let found = until_stopped(tick, attempt, &mut || {
            asked += 1;
            Step::<()>::Continue
        })
        .await;
        assert_eq!(found, Ok("answer"));
        assert_eq!(begun, 1, "the attempt was started once and kept");
        assert_eq!(asked, 3, "and asked at each tick it stayed pending");
    }

    /// Every finding about a task that was read from the Task Scheduler or from the task itself,
    /// planted with the marker: none of the ways this command says a task repeats what it holds.
    fn marked_findings() -> Vec<kr_controller::supervision::windows::Difference> {
        use crate::shown::marker::MARKER;
        use kr_controller::supervision::windows::{Difference, LogonType};

        vec![
            Difference::Program {
                found: MARKER.to_owned(),
                expected: std::path::PathBuf::from("kr-controller.exe"),
            },
            Difference::Arguments {
                found: MARKER.to_owned(),
                expected: "--starter".to_owned(),
            },
            Difference::WorkingDirectory {
                found: MARKER.to_owned(),
                expected: std::path::PathBuf::from("state"),
            },
            Difference::Actions(2),
            Difference::Triggered,
            Difference::Logon {
                found: Some(LogonType::S4U),
                expected: LogonType::InteractiveToken,
            },
            Difference::Logon {
                found: None,
                expected: LogonType::InteractiveToken,
            },
            Difference::RunLevel(MARKER.to_owned()),
            Difference::NotOnBatteries,
            Difference::StopsOnBatteries,
            Difference::WaitsForIdle,
            Difference::StopsWhenBusy,
            Difference::WaitsForNetwork,
            Difference::NotOnDemand,
            Difference::NotParallel(MARKER.to_owned()),
            Difference::TimeLimited(MARKER.to_owned()),
            Difference::Priority(MARKER.to_owned()),
            Difference::Disabled,
        ]
    }

    /// KR-REQ-07.12: each way a task can differ from the one this installation registers is said
    /// in this command's own words, one of its own for each, and never with what the task holds.
    #[test]
    fn each_way_a_task_differs_is_said_in_this_commands_words() {
        use crate::shown::marker::assert_unmarked;

        let findings = marked_findings();
        let said: Vec<String> = findings
            .iter()
            .map(|finding| task::difference(finding).into_string())
            .collect();
        assert_unmarked("a task's differences", &said);
        let distinct: std::collections::BTreeSet<&String> = said.iter().collect();
        assert_eq!(distinct.len(), said.len(), "each is its own: {said:?}");
        assert_eq!(
            said[5], "it logs on as S4U, not InteractiveToken",
            "a logon is said by the Task Scheduler's own name for it"
        );
        let daemon: Vec<String> = findings.iter().map(ToString::to_string).collect();
        assert!(
            daemon[0].contains(crate::shown::marker::MARKER),
            "the negative control: the daemon's own record of a refused launch says what it read"
        );
    }

    /// KR-REQ-07.12: `kr host startup` and `kr doctor` report whose the environment's scheduled task
    /// is, whether it is the one this installation registers, and whether a start can use it now,
    /// apart; the last result as one for all of the task's runs; and that the daemon it starts ends
    /// when the user signs out. A task read from the Task Scheduler never has what it holds
    /// repeated.
    #[test]
    fn a_task_is_reported_whose_valid_and_available_apart() {
        use crate::shown::marker::{MARKER, assert_unmarked};
        use kr_controller::supervision::windows::{
            Asked, Foreign, ForeignReason, LastResult, Outcome, Standing, TaskError,
        };

        let environment_id = kr_protocol::ids::EnvironmentId::new(kr_ipc::new_uuid());
        let name = kr_controller::supervision::windows::task_name(environment_id);
        let foreign = |reason| Foreign {
            name: name.clone(),
            environment_id,
            reason,
        };
        let report = |standing, program_present, session, last_result| task::Report {
            environment_id,
            standing,
            program_present,
            session,
            last_result,
        };

        let usable = report(
            Ok(Standing::Owned(Vec::new())),
            true,
            Some(2),
            Some(LastResult::Ended(0)),
        );
        assert!(usable.usable());
        let said = usable.describe().into_string();
        for part in [
            name.as_str(),
            "is this environment's own",
            "it is the one this installation registers",
            "you are signed in to login session 2",
            "its last run succeeded, for all of its runs",
            "signing out ends it and every session",
        ] {
            assert!(said.contains(part), "{part}: {said}");
        }
        let json = usable.json().json();
        assert_eq!(json["ownership"], "own");
        assert_eq!(json["valid"], true);
        assert_eq!(json["program_present"], true);
        assert_eq!(json["session"], 2);
        assert_eq!(json["interactive"], true);
        assert_eq!(json["last_result"], "0x00000000");
        assert_eq!(json["ends_at_sign_out"], true);

        let gone = report(Ok(Standing::Owned(Vec::new())), false, Some(0), None);
        assert!(
            !gone.usable(),
            "a task whose program has gone cannot start the daemon"
        );
        let said = gone.describe().into_string();
        assert!(said.contains("is not there"), "{said}");
        assert!(said.contains("login session 0"), "{said}");
        assert!(said.contains("its last result cannot be read"), "{said}");
        assert_eq!(gone.json().json()["interactive"], false);

        let stale = report(
            Ok(Standing::Owned(marked_findings())),
            true,
            Some(1),
            Some(LastResult::Ended(0x8007_10e0)),
        );
        assert!(!stale.usable());
        let said = stale.describe().into_string();
        assert!(
            said.contains("it differs from the one this installation registers"),
            "{said}"
        );
        assert!(
            said.contains("kr host startup --set standalone repairs it"),
            "{said}"
        );
        assert!(
            said.contains("its last run ended with code 0x00000000800710e0"),
            "{said}"
        );
        assert_eq!(stale.json().json()["valid"], false);
        assert_eq!(stale.json().json()["last_result"], "0x800710e0");

        let absent = report(Ok(Standing::Absent), true, Some(1), None);
        assert_eq!(absent.ownership(), "absent");
        assert!(
            absent
                .describe()
                .as_str()
                .contains("is not registered: run kr host startup --set standalone registers it")
        );
        let not_run = report(
            Ok(Standing::Owned(Vec::new())),
            true,
            None,
            Some(LastResult::NotRun),
        );
        assert!(
            not_run
                .describe()
                .as_str()
                .contains("it has not run since it was registered")
        );
        assert_eq!(not_run.json().json()["last_result"], "not_run");
        assert_eq!(
            report(
                Ok(Standing::Owned(Vec::new())),
                true,
                None,
                Some(LastResult::Running)
            )
            .json()
            .json()["last_result"],
            "running"
        );

        let mut renderings = Vec::new();
        for reason in [
            ForeignReason::Unreadable {
                said: MARKER.to_owned(),
            },
            ForeignReason::Account {
                user: MARKER.to_owned(),
                description: MARKER.to_owned(),
            },
            ForeignReason::Environment {
                description: MARKER.to_owned(),
            },
        ] {
            let found = report(
                Ok(Standing::Foreign(foreign(reason.clone()))),
                true,
                Some(1),
                None,
            );
            assert_eq!(found.ownership(), "foreign");
            let said = found.describe().into_string();
            assert!(
                said.contains("is not this environment's own")
                    && said.contains("kr neither replaces nor removes it"),
                "{said}"
            );
            renderings.push(said);
            renderings.push(found.json().json().to_string());
            renderings.push(
                task::error(&TaskError::Foreign(foreign(reason)), environment_id).into_string(),
            );
        }
        for error in [
            TaskError::Scheduler {
                asked: Asked::Register,
                outcome: Outcome::Ended(Some(1)),
                detail: MARKER.to_owned(),
            },
            TaskError::Scheduler {
                asked: Asked::Query,
                outcome: Outcome::NotStarted,
                detail: MARKER.to_owned(),
            },
            TaskError::Scheduler {
                asked: Asked::Register,
                outcome: Outcome::Unseen,
                detail: MARKER.to_owned(),
            },
            TaskError::Scheduler {
                asked: Asked::Remove,
                outcome: Outcome::Ended(None),
                detail: MARKER.to_owned(),
            },
            TaskError::ReadBack {
                name: MARKER.to_owned(),
                found: kr_controller::supervision::windows::ReadBack::Differs(marked_findings()),
                undone: true,
            },
            TaskError::ReadBack {
                name: MARKER.to_owned(),
                found: kr_controller::supervision::windows::ReadBack::Gone,
                undone: false,
            },
            TaskError::ReadBack {
                name: MARKER.to_owned(),
                found: kr_controller::supervision::windows::ReadBack::Unread(MARKER.to_owned()),
                undone: false,
            },
            TaskError::ReadBack {
                name: MARKER.to_owned(),
                found: kr_controller::supervision::windows::ReadBack::Foreign(foreign(
                    ForeignReason::Account {
                        user: MARKER.to_owned(),
                        description: MARKER.to_owned(),
                    },
                )),
                undone: true,
            },
            TaskError::Locked(MARKER.to_owned()),
            TaskError::Unwritten(MARKER.to_owned()),
        ] {
            let unreadable = report(Err(error.clone()), true, Some(1), None);
            assert_eq!(unreadable.ownership(), "unknown");
            renderings.push(unreadable.describe().into_string());
            renderings.push(unreadable.json().json().to_string());
            let said = task::error(&error, environment_id).into_string();
            assert!(said.contains(&name), "the task is named: {said}");
            renderings.push(said);
        }
        renderings.push(stale.describe().into_string());
        renderings.push(stale.json().json().to_string());
        assert_unmarked("the environment's scheduled task", &renderings);
        assert!(
            task::error(
                &TaskError::Scheduler {
                    asked: Asked::Remove,
                    outcome: Outcome::Ended(Some(5)),
                    detail: MARKER.to_owned(),
                },
                environment_id
            )
            .as_str()
            .contains("the Task Scheduler did not remove the scheduled task"),
            "a refusal says what was asked and its exit code"
        );
    }

    /// KR-REQ-07.12: a write of the document that failed after it published the new choice, as a
    /// write whose directory could not be flushed after its rename does, has the prior choice
    /// written back, and says so; a failed write that published nothing leaves the choice as it
    /// was.
    #[test]
    fn a_choice_a_failed_write_published_is_written_back() {
        let host = kr_ipc::testing::TempHost::create();
        let environment = host.environment();
        let writers = crate::barrier::hold_for_configuration(&environment)
            .expect("a program outside a store holds nothing");
        let permit = crate::barrier::permit(&writers, &crate::doctor::configuration::WRITTEN)
            .expect("permitted");
        assert_eq!(
            restore_choice(&environment, None, &permit).as_str(),
            "startup.controller is as it was"
        );
        // What a write that renamed its file into place and then failed leaves.
        crate::doctor::configuration::apply(
            &environment,
            &Change::ControllerStartup(Some(ControllerStartup::Standalone)),
            &permit,
        )
        .expect("the new choice is published");
        assert_eq!(
            restore_choice(&environment, None, &permit).as_str(),
            "startup.controller was written back as it was"
        );
        assert_eq!(Chosen::read(&environment).controller, None);
        crate::doctor::configuration::apply(
            &environment,
            &Change::ControllerStartup(Some(ControllerStartup::Service)),
            &permit,
        )
        .expect("another choice is published");
        assert_eq!(
            restore_choice(&environment, Some(ControllerStartup::Standalone), &permit).as_str(),
            "startup.controller was written back as it was"
        );
        assert_eq!(
            Chosen::read(&environment).controller,
            Some(ControllerStartup::Standalone)
        );
    }

    /// The daemon a starter starts writes to the log this command reads back.
    #[test]
    fn the_starter_writes_the_log_this_command_reads() {
        assert_eq!(kr_controller::supervision::windows::DAEMON_LOG, LOG_FILE);
    }

    /// KR-REQ-07.12: where a daemon answers after this command left its request for the task's
    /// starter, the request is a launch unless it was withdrawn before any starter took it; a
    /// request that was withdrawn is no launch, and the flag that says a requested daemon may still
    /// start is cleared with it.
    #[cfg(windows)]
    #[test]
    fn a_withdrawn_task_request_is_no_launch_where_a_daemon_answers() {
        let started = THE_TASK_START;
        let launched = Launching::default();
        launched.start_made(started);
        let withdrawn = Ok(kr_ipc::starter::Withdrawal::Withdrawn);
        assert!(launched_after_the_answer(withdrawn, started, &launched).is_none());
        assert!(
            launched.made().is_none() && !launched.may_still_start(),
            "no start was made, and no requested daemon may still start"
        );
        for taken in [
            Ok(kr_ipc::starter::Withdrawal::Taken),
            Err(kr_ipc::IpcError::io(
                "read",
                std::path::Path::new("claim"),
                std::io::Error::from(std::io::ErrorKind::PermissionDenied),
            )),
        ] {
            let launched = Launching::default();
            launched.start_made(started);
            assert!(launched_after_the_answer(taken, started, &launched).is_some());
            assert_eq!(launched.made(), Some(started));
            assert!(launched.may_still_start());
        }
    }

    /// KR-REQ-07.12: a Windows start that stopped on a refused bind says what became of its
    /// request, each of the three ways it can have ended: the request was withdrawn before a
    /// starter took it, a starter took it first, and neither could be told.
    #[cfg(windows)]
    #[test]
    fn a_windows_start_that_stopped_on_a_refused_bind_says_what_became_of_its_request() {
        let host = kr_ipc::testing::TempHost::create();
        let environment = host.environment();
        environment.create().expect("the environment's folders");
        let line = ListenLine {
            role: ListenRole::Control,
            refusal: ListenRefusal::Held { pid: None },
            path: endpoint_of(&environment, ListenRole::Control)
                .expect("an endpoint")
                .as_text(),
            daemon: 4242,
        };
        let log = Log {
            file: std::fs::File::create(host.root().join("daemon.log")).expect("a log"),
            path: host.root().join("daemon.log"),
            from: 0,
            tail: LOG_TAIL,
        };
        let asked = || windows::Asked {
            request: kr_ipc::new_uuid(),
            session: None,
            run: windows::Run::Confirmed,
        };
        let launching = || {
            let launched = Launching::default();
            launched.start_made(THE_TASK_START);
            launched
        };
        let said = |asked: &windows::Asked, launched: &Launching| match windows::stopped(
            &environment,
            asked,
            &line,
            &log,
            launched,
        ) {
            CliError::Unfinished { message, .. } => message.as_str().to_owned(),
            other => panic!("an unanswered start, not {other:?}"),
        };

        // No folder for the claims: the marker can be neither made nor read.
        let launched = launching();
        let untold = said(&asked(), &launched);
        assert!(
            untold.contains("whether its starter took the request cannot be told")
                && untold.contains("could not listen on its control endpoint"),
            "{untold}"
        );
        assert!(
            launched.made().is_some() && launched.may_still_start(),
            "a request whose taking cannot be told may have started a daemon"
        );

        // The claims folder is there and nobody took the request: it is withdrawn.
        let claims = environment.start_claims_dir();
        kr_ipc::paths::create_private_tree(environment.runtime_root(), &claims)
            .expect("the claims folder");
        let launched = launching();
        let withdrawn = said(&asked(), &launched);
        assert!(
            withdrawn.contains(
                "did not take the request to start the control daemon, so the request was withdrawn"
            ) && withdrawn.contains("could not listen on its control endpoint"),
            "{withdrawn}"
        );
        assert!(
            launched.made().is_none() && !launched.may_still_start(),
            "no start was made, and no requested daemon may still start"
        );

        // A starter took the request first: its marker holds nothing of a withdrawal.
        let taken = asked();
        kr_ipc::paths::create_new_owner_only_file(
            &claims.join(format!("{}.taken", taken.request)),
            b"",
        )
        .expect("a starter's marker");
        let launched = launching();
        let took = said(&taken, &launched);
        assert!(
            took.contains("took the request to start the control daemon for environment")
                && took.contains("the daemon did not answer")
                && !took.contains("withdrawn"),
            "{took}"
        );
        assert!(
            launched.made().is_some() && launched.may_still_start(),
            "a request a starter took may have started the daemon"
        );
    }

    /// KR-REQ-07.12: a failure after a run the Task Scheduler confirmed says it was asked to run
    /// the task; after one it did not confirm, it says so, and never that the task ran.
    #[cfg(windows)]
    #[test]
    fn a_run_the_task_scheduler_did_not_confirm_is_not_said_to_have_happened() {
        let environment_id = kr_protocol::ids::EnvironmentId::new(kr_ipc::new_uuid());
        let confirmed = windows::run_said(windows::Run::Confirmed, environment_id).into_string();
        assert!(
            confirmed.starts_with("the Task Scheduler was asked to run the scheduled task"),
            "{confirmed}"
        );
        let unconfirmed =
            windows::run_said(windows::Run::Unconfirmed, environment_id).into_string();
        assert!(
            unconfirmed.contains("did not confirm that it ran the scheduled task")
                && !unconfirmed.contains("was asked to run")
                && !unconfirmed.contains("was run"),
            "{unconfirmed}"
        );
    }

    /// KR-REQ-07.12 (the task's start, whole): a daemon answers while the request this command left
    /// for the task's starter is untaken. The start withdraws the request, says it launched nothing
    /// and clears the flag that a requested daemon may still start.
    #[cfg(windows)]
    #[tokio::test]
    async fn the_task_start_launches_nothing_where_a_daemon_answers_and_no_starter_took_the_request()
     {
        let host = kr_ipc::testing::TempHost::create();
        let paths = host.environment();
        let id = paths.environment_id();
        let endpoint = paths.controller_endpoint().expect("an endpoint");
        let listener = kr_ipc::endpoint::Listener::bind(&endpoint).expect("binds the endpoint");
        let daemon = tokio::spawn(async move {
            crate::host_restart::tests::answer_one_hello(&listener, id, false).await
        });
        let request = kr_ipc::new_uuid();
        kr_ipc::starter::leave_claim(
            &paths,
            &kr_ipc::starter::StartClaim {
                request,
                boot: kr_ipc::identity::boot_identity().expect("a boot identity"),
                deadline_boot_ms: kr_ipc::clock::boot_elapsed_ms() + 600_000,
            },
        )
        .expect("leaves the request");
        let asked = windows::Asked {
            request,
            session: None,
            run: windows::Run::Confirmed,
        };
        let log = Log::open(&paths.state_dir().join(LOG_FILE)).expect("the log");
        let launched = Launching::default();
        launched.start_made(THE_TASK_START);
        let (_client, started) = wait_for_the_task_start(
            &paths,
            &endpoint,
            BOUNDS,
            (tokio::time::Instant::now() + START_BOUND, &[]),
            (&launched, &unseen),
            (&asked, &log),
        )
        .await
        .expect("a daemon answered");
        assert!(started.is_none(), "an untaken request is no launch");
        assert!(
            launched.made().is_none() && !launched.may_still_start(),
            "no start was made, and no requested daemon may still start"
        );
        let _connection = daemon.await.expect("the daemon answered once");
    }

    /// KR-REQ-26.04: the login entry's start goes on only for this installation's own environment
    /// and a document that chooses the standalone start; every other case is refused before
    /// anything is claimed, and each refusal says what is true of the document: it chooses
    /// nothing, it chooses the other start, or it cannot be used at all and has to be put right
    /// before any start is chosen.
    #[test]
    fn the_login_entry_start_goes_on_only_for_this_installations_own_environment_and_the_standalone_start()
     {
        use kr_protocol::ids::EnvironmentId;

        let host = kr_ipc::testing::TempHost::create();
        let own = host.environment_id();
        let other = EnvironmentId::new(kr_ipc::new_uuid());
        let document = |name: &str, text: Option<&[u8]>| {
            let path = host.root().join(name);
            if let Some(text) = text {
                kr_ipc::paths::write_owner_only_file(&path, text).expect("writes a document");
            }
            Chosen::read_at(&path)
        };
        let said = |refusal: Option<Shown>| refusal.map(|words| words.to_string());

        let standalone = document(
            "standalone.json",
            Some(br#"{"version": 1, "revision": 1, "startup": {"controller": "standalone"}}"#),
        );
        assert_eq!(standalone.controller, Some(ControllerStartup::Standalone));
        assert!(login_start_refusal(own, Some((own, &standalone))).is_none());
        assert!(
            login_start_refusal(other, Some((own, &standalone))).is_some(),
            "an environment that is not this installation's own"
        );
        assert!(
            login_start_refusal(own, None).is_some(),
            "an installation with no environment of its own"
        );

        let nothing = document("absent.json", None);
        assert_eq!(nothing.controller, None);
        let words = said(login_start_refusal(own, Some((own, &nothing)))).unwrap_or_default();
        assert!(
            words.contains("this environment chooses no start for a control daemon")
                && words.contains(&nothing.setup_action().to_string()),
            "a document that chooses nothing says so and names the way to set one up: {words}"
        );

        let service = document(
            "service.json",
            Some(br#"{"version": 1, "revision": 1, "startup": {"controller": "service"}}"#),
        );
        assert_eq!(service.controller, Some(ControllerStartup::Service));
        let words = said(login_start_refusal(own, Some((own, &service)))).unwrap_or_default();
        assert!(
            words.contains("chooses the service start")
                && words.contains(&service.setup_action().to_string()),
            "a document that chooses the other start says which: {words}"
        );

        let unusable = document(
            "unusable.json",
            Some(br#"{"version": 1, "startup": {"controller": "elsewhere"}}"#),
        );
        assert_eq!(unusable.state, DocumentState::Invalid);
        let words = said(login_start_refusal(own, Some((own, &unusable)))).unwrap_or_default();
        assert!(
            words.contains(&format!("cannot be used ({})", unusable.state.as_str()))
                && words.contains("rewrite the document so that it is valid against its schema"),
            "a document that cannot be used says so and how to put it right: {words}"
        );
        assert!(
            !words.contains(SETUP_ACTION) && !words.contains("does not choose it"),
            "choosing a start does not mend a document that cannot be used: {words}"
        );
        assert_eq!(
            words.matches("cannot be used").count(),
            1,
            "the document's own words are said once: {words}"
        );
    }

    fn account(pairs: &[(&str, &str)]) -> std::collections::BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect()
    }

    fn read_as(
        variables: std::collections::BTreeMap<String, String>,
    ) -> kr_ipc::starter::AccountEnvironment {
        kr_ipc::starter::AccountEnvironment {
            variables,
            ..Default::default()
        }
    }

    fn roots_said(
        shell: (&str, &str),
        account: &std::collections::BTreeMap<String, String>,
    ) -> Option<String> {
        root_not_the_accounts(shell, account).map(|words| words.to_string())
    }

    const LOCAL: &str = r"C:\Users\kr\AppData\Local";
    const RUN: &str = r"C:\Users\kr\AppData\Local\KalaReach\run";
    const STATE: &str = r"C:\Users\kr\AppData\Local\KalaReach";
    const RUN_AT_C: &str = r"C:\KalaReach\run";
    const STATE_AT_C: &str = r"C:\KalaReach";

    /// KR-REQ-26.04: this shell's two roots are compared with the roots the account gives a process
    /// it starts, root by root and not variable by variable: the account's defaults below its
    /// `LOCALAPPDATA` are the same roots as a shell's variable that names them, a place spelled with
    /// another case, `/`, a final separator or the verbatim prefix is the same place, and a root
    /// that only one side sets is a difference when the places differ.
    #[test]
    fn this_shells_roots_are_the_accounts_when_they_are_the_same_places() {
        let defaults = account(&[("LOCALAPPDATA", LOCAL)]);
        assert_eq!(roots_said((RUN, STATE), &defaults), None, "the defaults");
        // A shell that sets a variable to the account's default, in any spelling, is not refused.
        assert_eq!(
            roots_said(
                (
                    r"\\?\c:/users/KR/appdata/local/KALAREACH/run/",
                    r"C:\Users\kr\AppData\Local\KalaReach\"
                ),
                &defaults
            ),
            None,
            "an override equal to the account's default"
        );
        // An account whose application data ends in a separator has the same defaults.
        assert_eq!(
            roots_said(
                (RUN, STATE),
                &account(&[("LOCALAPPDATA", r"C:\Users\kr\AppData\Local\")])
            ),
            None,
            "a final separator in the account's LOCALAPPDATA"
        );
        // Roots the account sets for itself are held to as they are, with no LOCALAPPDATA.
        let persistent = account(&[
            ("KR_RUNTIME_DIR", r"D:\kr\run"),
            ("KR_STATE_DIR", r"D:\kr\state"),
        ]);
        assert_eq!(
            roots_said((r"d:/KR/run/", r"\\?\D:\kr\state"), &persistent),
            None,
            "persistent overrides spelled another way"
        );
        // One variable the account sets and the other it does not.
        let mixed = account(&[("KR_STATE_DIR", r"D:\kr\state"), ("LOCALAPPDATA", LOCAL)]);
        assert_eq!(roots_said((RUN, r"D:\kr\state"), &mixed), None);
    }

    /// KR-REQ-26.04: a root of this shell that is not the account's is refused, and the words name
    /// which: the runtime root alone, the state root alone, a root the account sets and this shell
    /// does not have, and a root this shell sets and the account does not.
    #[test]
    fn a_root_that_is_not_the_accounts_is_refused_and_named() {
        let defaults = account(&[("LOCALAPPDATA", LOCAL)]);
        let said = roots_said((r"D:\elsewhere\run", STATE), &defaults).unwrap_or_default();
        assert!(
            said.contains("runtime root") && !said.contains("state root"),
            "a change to the runtime root alone: {said}"
        );
        let said = roots_said((RUN, r"D:\elsewhere"), &defaults).unwrap_or_default();
        assert!(
            said.contains("state root") && !said.contains("runtime root"),
            "a change to the state root alone: {said}"
        );
        let given = account(&[("KR_RUNTIME_DIR", r"D:\kr\run"), ("LOCALAPPDATA", LOCAL)]);
        let said = roots_said((RUN, STATE), &given).unwrap_or_default();
        assert!(
            said.contains("runtime root"),
            "a variable the account has and this shell does not: {said}"
        );
        let said = roots_said((r"D:\kr\run", STATE), &defaults).unwrap_or_default();
        assert!(
            said.contains("runtime root"),
            "a variable this shell has and the account does not: {said}"
        );
        // A parent is not the place: a root inside another is another place.
        assert!(roots_said((RUN, r"C:\Users\kr\AppData\Local\KalaReach\x"), &defaults).is_some());
    }

    /// KR-REQ-26.04: a root of the account that names a place only where a process runs, a path
    /// from no drive, `C:` or `C:x` for the current directory of a drive, or `\x` for the current
    /// drive, cannot be compared with a root of this shell and is refused, as is an account that
    /// gives no root and no `LOCALAPPDATA` for the root to be told from.
    #[test]
    fn a_root_the_account_gives_that_is_not_from_a_drive_or_a_share_is_refused() {
        for relative in ["state", r"..\state", "C:", "C:state", r"\state", ""] {
            let given = account(&[("KR_STATE_DIR", relative), ("LOCALAPPDATA", LOCAL)]);
            let said = roots_said((RUN, r"C:\"), &given).unwrap_or_default();
            assert!(
                said.contains("does not start at a drive or a share"),
                "{relative:?}: {said}"
            );
        }
        let said = roots_said(
            (RUN, STATE),
            &account(&[("LOCALAPPDATA", r"AppData\Local")]),
        )
        .unwrap_or_default();
        assert!(
            said.contains("does not start at a drive or a share"),
            "a relative LOCALAPPDATA: {said}"
        );
        for place in [r"\\server\share\kr", r"\\?\C:\kr", "C:/kr"] {
            let given = account(&[("KR_STATE_DIR", place), ("KR_RUNTIME_DIR", place)]);
            assert_eq!(
                roots_said((place, place), &given),
                None,
                "{place}: a share, a verbatim path and a path with / start at a root"
            );
        }
        let said = roots_said((RUN, STATE), &account(&[])).unwrap_or_default();
        assert!(
            said.contains("neither KR_RUNTIME_DIR nor LOCALAPPDATA"),
            "{said}"
        );
        // A drive's current directory is not its root, whatever the shell holds.
        let said = roots_said(
            (RUN, r"C:\"),
            &account(&[("KR_STATE_DIR", "C:"), ("LOCALAPPDATA", LOCAL)]),
        )
        .unwrap_or_default();
        assert!(said.contains("state root"), "{said}");
    }

    /// KR-REQ-26.04: the roots compared are the ones this command resolved, whole as text, and an
    /// account whose environment cannot be read is a refusal that says so.
    #[test]
    fn the_roots_compared_are_this_commands_own_and_an_account_that_cannot_be_read_refuses() {
        let host = kr_ipc::testing::TempHost::create();
        let runtime = host.paths().runtime_root().to_string_lossy().into_owned();
        let state = host.paths().state_root().to_string_lossy().into_owned();
        // This host's roots are not places of the account's drive, so they are refused, runtime
        // root first, and the words show the root of this shell that was compared.
        let said = roots_refusal(
            host.paths(),
            Ok(read_as(account(&[("LOCALAPPDATA", LOCAL)]))),
        )
        .map(|words| words.to_string())
        .unwrap_or_default();
        assert!(
            said.contains("runtime root") && said.contains(&runtime) && !said.contains(&state),
            "{said}"
        );
        let said = roots_refusal(
            host.paths(),
            Err(std::io::Error::other("the token is closed")),
        )
        .map(|words| words.to_string())
        .unwrap_or_default();
        assert!(
            said.starts_with("the account's environment could not be read")
                && said.ends_with("nothing was started"),
            "{said}"
        );
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt as _;

            let root = kr_ipc::testing::PrivateTempDir::create();
            let odd = root.path().join(std::ffi::OsStr::from_bytes(b"r-\xff"));
            let paths = HostPaths::new(odd, root.path().join("s")).expect("roots");
            let said = roots_refusal(&paths, Ok(read_as(account(&[("LOCALAPPDATA", LOCAL)]))))
                .map(|words| words.to_string())
                .unwrap_or_default();
            assert!(said.contains("is not text"), "{said}");
        }
    }

    /// KR-REQ-26.04: the default roots below the account's `LOCALAPPDATA` are told only from a base
    /// that starts at a drive or a share: `HostPaths` joins the directories to the base as it is, so
    /// a base of `C:` makes `C:KalaReach`, a place that resolves from the drive's current directory,
    /// and not `C:\KalaReach`. A base that is a drive's root, `C:\`, makes the roots it seems to.
    #[test]
    fn a_local_application_data_that_is_a_drives_current_directory_is_refused_before_the_defaults_are_made()
     {
        let said = roots_said((RUN_AT_C, STATE_AT_C), &account(&[("LOCALAPPDATA", "C:")]))
            .unwrap_or_default();
        assert!(
            said.contains("LOCALAPPDATA") && said.contains("does not start at a drive or a share"),
            "a base of C: is not the drive's root: {said:?}"
        );
        assert_eq!(
            roots_said(
                (RUN_AT_C, STATE_AT_C),
                &account(&[("LOCALAPPDATA", r"C:\")])
            ),
            None,
            "a base that is a drive's root makes C:\\KalaReach\\run and C:\\KalaReach"
        );
        // A base that names the drive's directory by a relative name is no better.
        let said = roots_said(
            (RUN_AT_C, STATE_AT_C),
            &account(&[("LOCALAPPDATA", "C:AppData")]),
        )
        .unwrap_or_default();
        assert!(said.contains("LOCALAPPDATA"), "{said:?}");
    }

    /// KR-REQ-26.04: a root variable that the account sets to a value that is not text is one
    /// `HostPaths` keeps, so it is refused, naming the variable, before any default below the
    /// account's `LOCALAPPDATA` stands in for it.
    #[test]
    fn a_root_variable_the_account_sets_to_a_value_that_is_not_text_is_refused_by_name() {
        let host = kr_ipc::testing::TempHost::create();
        for root in ["KR_RUNTIME_DIR", "KR_STATE_DIR"] {
            let account = kr_ipc::starter::AccountEnvironment {
                variables: account(&[("LOCALAPPDATA", LOCAL)]),
                roots_not_text: vec![root],
            };
            let said = roots_refusal(host.paths(), Ok(account))
                .map(|words| words.to_string())
                .unwrap_or_default();
            assert!(
                said.contains(&format!("the account's {root} is not text")),
                "{root}: {said}"
            );
        }
    }

    /// What `login_start_with` was asked to do, recorded by the stand-ins a case hands it.
    #[derive(Default)]
    struct Calls {
        roots: std::cell::Cell<u32>,
        started: std::cell::RefCell<Vec<(kr_protocol::ids::EnvironmentId, PathBuf)>>,
        noted: std::cell::RefCell<Vec<(PathBuf, String)>>,
    }

    /// Runs `login_start_with` with the roots check, the start and the log replaced by recorders.
    async fn started_with(
        paths: &HostPaths,
        asked: &str,
        roots: Option<&'static str>,
        start: std::result::Result<(), &'static str>,
        calls: &Calls,
    ) -> Result<()> {
        login_start_with(
            paths,
            asked,
            |_| {
                calls.roots.set(calls.roots.get() + 1);
                roots.map(Shown::said)
            },
            async |environment: KnownEnvironment| {
                calls.started.borrow_mut().push((
                    environment.environment_id,
                    environment.paths.state_dir().to_path_buf(),
                ));
                start.map_err(|words| CliError::Other(Shown::said(words)))
            },
            |environment, line| {
                calls
                    .noted
                    .borrow_mut()
                    .push((environment.state_dir().to_path_buf(), line.to_owned()));
            },
        )
        .await
    }

    /// The words of a refusal, or what else the command did, for the case to assert on.
    fn refused_with(result: Result<()>) -> String {
        match result {
            Err(CliError::HostUnavailable(words)) => words.to_string(),
            Err(other) => format!("not a refusal: {other}"),
            Ok(()) => "not a refusal: the start went on".to_owned(),
        }
    }

    /// KR-REQ-26.04: the login entry's start, whole but for the scheduled task, the account's
    /// environment and the log file, which a case hands in: every refusal comes before the start
    /// is asked, and each of the three that can name this installation's own environment is one
    /// line in that environment's log, and the other environment's is no line anywhere.
    #[tokio::test]
    async fn the_login_entry_start_refuses_before_it_starts_and_writes_only_its_own_log() {
        let host = kr_ipc::testing::TempHost::create();
        let own = host.environment_id();
        let own_state = host.environment().state_dir().to_path_buf();
        let standalone =
            br#"{"version": 1, "revision": 1, "startup": {"controller": "standalone"}}"#;
        let document = crate::doctor::configuration::document_path(&host.environment());

        // An argument that is no identifier is a usage mistake and nothing else happens.
        let calls = Calls::default();
        let result = started_with(host.paths(), "not-an-id", None, Ok(()), &calls).await;
        assert!(matches!(result, Err(CliError::Usage(_))));
        assert_eq!(calls.roots.get(), 0);
        assert!(calls.started.borrow().is_empty() && calls.noted.borrow().is_empty());

        // Another environment: refused with both identifiers, nothing started, no log line, and the
        // roots are not even looked at.
        kr_ipc::paths::write_owner_only_file(&document, standalone).expect("the document");
        let other = kr_protocol::ids::EnvironmentId::new(kr_ipc::new_uuid());
        let calls = Calls::default();
        let said = refused_with(
            started_with(host.paths(), &other.to_string(), None, Ok(()), &calls).await,
        );
        assert!(
            said.contains(&other.to_string()) && said.contains(&own.to_string()),
            "{said}"
        );
        assert_eq!(calls.roots.get(), 0);
        assert!(
            calls.started.borrow().is_empty() && calls.noted.borrow().is_empty(),
            "another environment's refusal is standard error alone"
        );

        // This installation's own environment, a document that chooses nothing: one line in its log.
        kr_ipc::paths::write_owner_only_file(&document, br#"{"version": 1, "revision": 1}"#)
            .expect("a document that chooses nothing");
        let calls = Calls::default();
        let said =
            refused_with(started_with(host.paths(), &own.to_string(), None, Ok(()), &calls).await);
        assert!(
            said.contains("chooses no start for a control daemon"),
            "{said}"
        );
        assert_eq!(
            calls.roots.get(),
            0,
            "the document is refused before the roots are read"
        );
        assert!(calls.started.borrow().is_empty());
        assert_eq!(*calls.noted.borrow(), vec![(own_state.clone(), said)]);

        // Roots that are not the account's: one line, and the start is not asked.
        kr_ipc::paths::write_owner_only_file(&document, standalone).expect("the document");
        let calls = Calls::default();
        let said = refused_with(
            started_with(
                host.paths(),
                &own.to_string(),
                Some("the roots differ"),
                Ok(()),
                &calls,
            )
            .await,
        );
        assert_eq!(said, "the roots differ");
        assert_eq!(calls.roots.get(), 1);
        assert!(calls.started.borrow().is_empty());
        assert_eq!(*calls.noted.borrow(), vec![(own_state.clone(), said)]);

        // Everything holds: the start is asked once for this installation's environment, and a
        // start that succeeds leaves no line.
        let calls = Calls::default();
        started_with(host.paths(), &own.to_string(), None, Ok(()), &calls)
            .await
            .expect("the start goes on");
        assert_eq!(*calls.started.borrow(), vec![(own, own_state.clone())]);
        assert!(calls.noted.borrow().is_empty());

        // A start that fails is that failure, and one line in the log.
        let calls = Calls::default();
        let result = started_with(
            host.paths(),
            &own.to_string(),
            None,
            Err("the daemon did not answer"),
            &calls,
        )
        .await;
        assert!(
            matches!(&result, Err(CliError::Other(words)) if words.to_string() == "the daemon did not answer")
        );
        assert_eq!(calls.started.borrow().len(), 1);
        assert_eq!(
            *calls.noted.borrow(),
            vec![(own_state, "the daemon did not answer".to_owned())]
        );
    }

    /// KR-REQ-26.04: an installation with no identity of its own is refused, and the refusal makes
    /// none: the state root is as it was, with no directory, identity or log in it.
    #[tokio::test]
    async fn the_login_entry_start_makes_no_identity_for_an_installation_that_has_none() {
        let root = kr_ipc::testing::PrivateTempDir::create();
        let paths = HostPaths::new(root.path().join("r"), root.path().join("s")).expect("roots");
        let asked = kr_protocol::ids::EnvironmentId::new(kr_ipc::new_uuid());
        let calls = Calls::default();
        let said =
            refused_with(started_with(&paths, &asked.to_string(), None, Ok(()), &calls).await);
        assert!(said.contains("no environment of its own"), "{said}");
        assert!(calls.started.borrow().is_empty() && calls.noted.borrow().is_empty());
        assert_eq!(calls.roots.get(), 0);
        assert!(
            std::fs::read_dir(root.path())
                .expect("the tree")
                .next()
                .is_none(),
            "no root, identity or log was made"
        );
    }

    /// A way of starting this build does not know is refused by naming the ones it does, and what
    /// was typed is not repeated.
    #[test]
    fn a_way_of_starting_this_build_does_not_know_is_not_repeated() {
        use crate::shown::marker::{MARKER, assert_unmarked, failure_renderings};

        let host = kr_ipc::testing::TempHost::create();
        let refused = run(
            host.paths(),
            &StartupArguments {
                set: Some(MARKER.to_owned()),
                clear: false,
            },
            false,
        )
        .expect_err("no such way of starting");
        assert_eq!(
            refused.to_string(),
            "the value given is not a way of starting the control daemon: choose standalone or \
             service"
        );
        assert_unmarked(
            "a way of starting this build does not know",
            &failure_renderings(refused),
        );
    }
}
