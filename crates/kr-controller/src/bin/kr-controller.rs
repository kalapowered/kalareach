//! The KalaReach control daemon process.
//!
//! One per OS user and environment. It takes the environment's singleton lock, advances its
//! generation, rebuilds its directory of workers by challenging each one, and then serves two
//! sockets: the owner-only rendezvous socket a starting worker reports itself on, and the client
//! endpoint the `kr` command line reaches.
//!
//! Stopping this process does not stop a session. Workers belong to the platform's service
//! manager, and a replacement daemon finds them again through the registry and their descriptors.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, ValueEnum};
use kr_crypto::store::{KeyOwner, StoreSelection};
use kr_ipc::install::Running;
use kr_ipc::paths::HostPaths;
use kr_ipc::verify::{CONTROLLER_SECRET_SERVICE, ControllerIdentity};
use kr_protocol::ids::BuildId;
use kr_shell_integration::host::package::PACKAGE_ROOT_VARIABLE;

/// The release this build reports.
const RELEASE: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Parser)]
#[command(
    name = "kr-controller",
    version,
    about = "The KalaReach control daemon. One per OS user and environment."
)]
struct Arguments {
    /// The per-user runtime directory. The platform default is used when this is absent.
    #[arg(long)]
    runtime_dir: Option<PathBuf>,
    /// The per-user state directory. The platform default is used when this is absent.
    #[arg(long)]
    state_dir: Option<PathBuf>,
    /// The worker executable this daemon starts.
    #[arg(long)]
    worker: Option<PathBuf>,
    /// Where this daemon keeps its device keys.
    ///
    /// The default is the platform's own credential store, which is what an installed host uses.
    /// `file` puts them in this environment's `secrets` directory instead, and is for a test, a
    /// bench or a demonstration run, whose keys belong to the run and go with it.
    #[arg(long, value_enum, default_value_t = SecretStoreChoice::Platform)]
    secret_store: SecretStoreChoice,
    /// Start in a session and a process group of its own, with no controlling terminal.
    ///
    /// For a command that starts this daemon on demand, as `kr new` does under the standalone
    /// start: the daemon outlives that command, and nothing the terminal the command ran in does, a
    /// hangup, an interrupt or the end of a login, reaches it. The process it is given must not
    /// already lead a process group, which a process a program starts directly never does. Started
    /// by a command of a session on Linux, in the service that session runs in, the daemon then
    /// moves into a scope of its own, where the user's service manager answers, so that the end of
    /// that service does not end it.
    #[cfg(unix)]
    #[arg(long)]
    own_session: bool,
    /// Seed the catalogue from the signed generation compiled into this build.
    ///
    /// A shipped build always seeds, and refuses the bundle until the production root exists. A
    /// build with debug assertions trusts the development lineage's root, which anybody can sign
    /// with, so it seeds only when asked: a test that starts this daemon and expects an empty
    /// catalogue is not changed by it.
    #[cfg(debug_assertions)]
    #[arg(long)]
    seed: bool,
    /// Run as the environment's starter rather than as its daemon.
    ///
    /// Windows only, where the environment's scheduled task runs this: it takes the one launch
    /// the daemon has handed over, or a request to start the daemon, creates that process outside
    /// this one's job, and exits. The environment is the one the two roots hold.
    #[arg(long, requires_all = ["runtime_dir", "state_dir"])]
    starter: bool,
}

/// The store a daemon was told to keep its device keys in, as the command line spells it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum SecretStoreChoice {
    /// The operating system's credential store, with the fallback section 10 allows.
    Platform,
    /// This environment's own `secrets` directory, named deliberately.
    File,
}

impl From<SecretStoreChoice> for StoreSelection {
    fn from(choice: SecretStoreChoice) -> Self {
        match choice {
            SecretStoreChoice::Platform => Self::Platform,
            SecretStoreChoice::File => Self::File,
        }
    }
}

/// Runs the daemon.
pub fn main() -> ExitCode {
    // A program whose release is being removed starts nothing, not even the printing of its version
    // or of a usage error, so the release is asked about before the command line is allowed to
    // end the process.
    let arguments = match Arguments::try_parse() {
        Ok(arguments) => arguments,
        Err(error) => {
            if let Err(refusal) = kr_ipc::install::this_process() {
                eprintln!("kr-controller: {refusal}");
                return ExitCode::FAILURE;
            }
            error.exit()
        }
    };
    // Before any thread exists, and before the release is held, which can take a while: a session is
    // the calling process's to leave, and nothing the terminal does may reach the daemon from here
    // on. A process that already leads its session is the image a start replaced itself with
    // below, and has nothing to leave.
    #[cfg(unix)]
    if arguments.own_session && !kr_ipc::identity::leads_its_session() {
        if let Err(error) = rustix::process::setsid() {
            eprintln!("kr-controller: could not start a session of its own: {error}");
            return ExitCode::FAILURE;
        }
        // Started by a command of a session, the daemon is in that session's service, and the end
        // of the service would end it. This replaces the process with itself in a scope of its own
        // where the platform lets it, and returns only when it stays.
        #[cfg(target_os = "linux")]
        if let Some(why) = kr_controller::supervision::leave_the_service_it_started_in() {
            eprintln!("kr-controller: stays in the service it was started in: {why}");
        }
    }
    // Before the daemon serves a request or starts a worker: a daemon of an installed release holds
    // that release for as long as it runs, which covers the workers it starts from it until each
    // holds the release itself, and does not start at all once the release is being removed.
    let running = match kr_ipc::install::this_process() {
        Ok(running) => running,
        Err(error) => {
            eprintln!("kr-controller: {error}");
            return ExitCode::FAILURE;
        }
    };
    // A manifest that names a level this daemon does not retain would have an update go on over a
    // worker it cannot read, so such a release does not start.
    if let Some(manifest) = running.manifest() {
        let unspoken = kr_protocol::retained::levels_not_spoken(&manifest.retained_levels);
        if !unspoken.is_empty() {
            let named: Vec<String> = unspoken.iter().map(ToString::to_string).collect();
            eprintln!(
                "kr-controller: this release's manifest names the compatibility level {} to retain, \
                 and this daemon does not retain it, so it does not start",
                named.join(", ")
            );
            return ExitCode::FAILURE;
        }
    }
    if arguments.starter {
        return starter(&arguments);
    }
    // After the release is held and the manifest read, and before the runtime has a thread and
    // before the daemon makes a socket, a lock, a store or a key: a daemon whose security library
    // cannot start says so in its log and ends.
    if let Err(failure) = kr_crypto::start::start() {
        return library_did_not_start(&failure);
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("kr-controller: could not start: {error}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(run(arguments, running)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            // A refused bind of an endpoint is one line of a fixed grammar, which the command that
            // started this daemon reads back; every other failure is the bare error.
            match error.downcast_ref::<kr_controller::local_endpoints::BindFailure>() {
                Some(failure) => eprintln!("{}", failure.line(std::process::id())),
                None => eprintln!("kr-controller: {error}"),
            }
            ExitCode::FAILURE
        }
    }
}

/// Says in the log why the security library did not start, and gives the status that ends the daemon.
///
/// Three lines go to standard error, which is the log: what a person reads, the library's own
/// account, and the line the command that started this daemon reads back. They go in one call, so
/// that, to a log opened for appending, the lines of another start do not come between them. A
/// short write or a full disk can still leave a part of them, and a part is not taken for the last
/// line (the command reads whole lines only).
fn library_did_not_start(failure: &kr_crypto::start::StartFailure) -> ExitCode {
    use std::io::Write as _;

    let lines = format!(
        "kr-controller: {}\nkr-controller: detail: {}\n{}\n",
        failure.sentence(kr_crypto::start::Ask::Host),
        failure.detail(),
        kr_ipc::listen::LibraryLine::written(std::process::id()),
    );
    // A log that cannot be written has no way to say so.
    let _ = std::io::stderr().lock().write_all(lines.as_bytes());
    ExitCode::from(failure.status())
}

async fn run(
    arguments: Arguments,
    running: &'static Running,
) -> Result<(), Box<dyn std::error::Error>> {
    // A daemon of an installed release starts its own release's worker with its own release's
    // shell packages, and nothing that names another program or other packages is taken: a session
    // it launched with them would run a release the host's store does not hold for it.
    if running.store().is_some() {
        if arguments.worker.is_some() {
            return Err(
                "a daemon of an installed release starts its own release's worker, and \
                        --worker names another program; start it without --worker"
                    .into(),
            );
        }
        if std::env::var_os(PACKAGE_ROOT_VARIABLE).is_some() {
            return Err(format!(
                "a daemon of an installed release starts sessions with its own release's shell \
                 packages, and {PACKAGE_ROOT_VARIABLE} names others; start it with \
                 {PACKAGE_ROOT_VARIABLE} unset"
            )
            .into());
        }
    }
    let paths = match (arguments.runtime_dir, arguments.state_dir) {
        (Some(runtime), Some(state)) => HostPaths::new(runtime, state)?,
        (runtime, state) => {
            let discovered = HostPaths::discover()?;
            HostPaths::new(
                runtime.unwrap_or_else(|| discovered.runtime_root().to_path_buf()),
                state.unwrap_or_else(|| discovered.state_root().to_path_buf()),
            )?
        }
    };
    let environment_id = paths.open_environment_id()?;
    let environment = paths.environment(environment_id);
    environment.create()?;

    // The identity is created once, on a genuine first start, and loaded every time after that. A
    // missing key on a later start is a recovery condition: every live worker holds the public
    // half, and section C makes rotation something that closes them all, never something that
    // happens because a store was empty.
    //
    // This runs inside `Controller::start`, after the environment's singleton lock is held, so two
    // daemons starting at once cannot both decide they are the first.
    let secrets_dir = environment.secrets_dir();
    let marker = environment.state_dir().join("controller-identity");
    let selection = StoreSelection::from(arguments.secret_store);
    let open_identity = move || -> kr_controller::Result<ControllerIdentity> {
        let store = selection
            .open(CONTROLLER_SECRET_SERVICE, &secrets_dir, KeyOwner::Host)
            .map_err(|error| kr_controller::ControllerError::NotConfigured(error.to_string()))?;
        // Named in the daemon's own output, so a run's log says where its keys went rather than
        // leaving it to be worked out from the command line that started it.
        println!("kr-controller: keys in {}", store.store.describe());
        let initialised_before = marker.exists();
        let identity =
            ControllerIdentity::open(store.store.as_ref(), environment_id, initialised_before)
                .map_err(|error| {
                    kr_controller::ControllerError::NotConfigured(error.to_string())
                })?;
        if !initialised_before {
            kr_ipc::paths::write_owner_only_file(
                &marker,
                format!("{:?}\n", store.kind).as_bytes(),
            )?;
        }
        Ok(identity)
    };

    // The program the environment's scheduled task runs, which the Windows supervisor expects the
    // task to name: the one the setup step registered. For a release of a store that is the
    // store's own stable path, so that an update does not leave it naming a release that has gone;
    // otherwise it is the daemon beside the programs this one is. No other supervisor reads it.
    let daemon_program = running.stable(kr_ipc::install::Program::Controller);
    let worker_program = arguments.worker.unwrap_or_else(default_worker_program);
    let release = running.stated_release(RELEASE);
    let build_id = BuildId::new(format!("kr-controller/{release}"))?;
    // Held until the daemon has taken its environment: an update that switches `current` from then
    // on hands the environment over first.
    let controller = {
        let _starting = hold_the_start(running, &paths, &environment)?;
        kr_controller::service::Controller::start(kr_controller::service::ControllerSetup {
            paths: environment.clone(),
            environment_id,
            identity: Box::new(open_identity),
            secret_store: selection,
            boot_identity: kr_ipc::identity::boot_identity()?,
            supervisor: kr_controller::supervision::detect(&environment, &daemon_program),
            worker_program,
            build_id,
            release: release.to_owned(),
            // An installed release's own packages; otherwise the installation's own package
            // directory, or whatever KR_SHELL_PACKAGES names.
            shell_packages: running.shells(),
            // The daemon is this host's local presenter: a session created here or on a paired
            // device can ask for a local tab, and the daemon is the only party that can open one.
            terminal: Box::new(
                kr_controller::supervision::InstalledTerminals::in_environment(
                    environment.state_dir().to_path_buf(),
                ),
            ),
        })
        .await?
    };
    // A backup pass that is reading and sealing is told to stop however this function ends, so that
    // ending the process does not wait for it to finish its members.
    let _stop_backup_production = controller.stop_backup_production_when_dropped();
    // The catalogue is seeded from the generation compiled into this build at every start, before
    // the local endpoints are bound. The network endpoint, where the host has one, is bound inside
    // `Controller::start`; a request on it meanwhile waits for the catalogue's lock. A seed that
    // fails or does nothing is reported and the daemon starts all the same.
    #[cfg(debug_assertions)]
    let seeds = arguments.seed;
    #[cfg(not(debug_assertions))]
    let seeds = true;
    if seeds {
        match kr_plugin_catalogue::SeedBundle::embedded() {
            Ok(bundle) => {
                let outcome = controller.seed_catalogue(&bundle).await;
                println!("kr-controller: bundled catalogue: {}", outcome.report());
            }
            Err(error) => {
                eprintln!("kr-controller: the bundled catalogue is not whole: {error}");
            }
        }
    }
    // Every delivery exchange goes to an origin it already knows: a notification, a status
    // question and a renewal to the gateway its credential names, and a webhook message to the
    // address its owner configured. Each goes through the managed transport of that origin, and
    // through the proxy this daemon started with, the one its network endpoint uses.
    controller.attach_managed_delivery()?;

    let kr_controller::local_endpoints::LocalEndpoints {
        rendezvous,
        control: clients,
        chunks,
    } = kr_controller::local_endpoints::bind_local_endpoints(&environment)?;
    // The endpoints are bound, so this daemon serves: a command's record of an attempt to stop
    // another daemon is of no use to anyone now, and only a record that names this daemon as the
    // one to stop is left.
    if let Ok(own) = kr_ipc::identity::current_process_start_identity() {
        kr_controller::attempt::remove_those_that_stop_another_daemon(&environment, &own);
    }
    println!(
        "kr-controller: environment {environment_id} generation {}",
        controller.generation()
    );

    // Taken once the start has completed and before the local endpoints are served, so that a
    // daemon that answers a request has it. A signal that arrives during the start ends the process at once,
    // as it always has; the next start recovers what that cut short.
    let stopped = stop_signal()?;

    let rendezvous_task =
        tokio::spawn(std::sync::Arc::clone(&controller).serve_rendezvous(rendezvous));
    let client_task = tokio::spawn(std::sync::Arc::clone(&controller).serve_clients(clients));
    let chunk_task = tokio::spawn(kr_controller::transfer::serve_chunks(
        std::sync::Arc::downgrade(&controller),
        chunks,
    ));
    tokio::select! {
        result = rendezvous_task => result??,
        result = client_task => result??,
        result = chunk_task => result?,
        result = tokio::signal::ctrl_c() => result?,
        // The signal a service manager stops this daemon with. It ends the daemon as an interrupt
        // does, and stops no session: the workers belong to the service manager.
        () = stopped => {}
        // An update of this host, which a daemon of the new release replaces this one for. Like
        // any other stop, it stops no session: the workers belong to the service manager.
        () = controller.handed_over() => {
            println!("kr-controller: stopped: an update of this host replaces this daemon");
        }
        // A stop requested on the local socket, whose answer has been written. Like any other
        // stop, it stops no session: the workers belong to the service manager.
        () = controller.stop_requested() => {
            println!("kr-controller: stopped: a stop was requested on the local socket");
        }
    }
    // A clean stop closes the calls on the owner's own key before the stores close.
    controller.close_host_calls_for_stop().await;
    Ok(())
}

/// Listens for SIGTERM, which launchd and systemd send at a stop, and resolves once it arrives.
#[cfg(unix)]
fn stop_signal() -> std::io::Result<impl Future<Output = ()>> {
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    Ok(async move {
        terminate.recv().await;
    })
}

/// Windows has no SIGTERM and no service manager that sends one, so a daemon there waits for no
/// stop signal.
#[cfg(not(unix))]
fn stop_signal() -> std::io::Result<impl Future<Output = ()>> {
    Ok(std::future::pending())
}

/// Runs this process as the environment's starter.
#[cfg(windows)]
fn starter(arguments: &Arguments) -> ExitCode {
    let (Some(runtime), Some(state)) = (&arguments.runtime_dir, &arguments.state_dir) else {
        return ExitCode::FAILURE;
    };
    ExitCode::from(kr_controller::supervision::windows::run_starter(runtime, state) as u8)
}

/// A starter exists only where a scheduled task starts each worker.
#[cfg(not(windows))]
fn starter(_arguments: &Arguments) -> ExitCode {
    eprintln!(
        "kr-controller: --starter runs only on Windows, where the environment's scheduled task \
         starts it"
    );
    ExitCode::FAILURE
}

/// Holds the store's start, where this is a daemon of an installed release, until the daemon has
/// taken its environment, and records the roots it serves and the document it reads.
///
/// Held shared, as every starting daemon of the store holds it, and an update takes it exclusively
/// while it switches `current`. So `current` cannot change between this daemon's look at it and its
/// taking the environment: a daemon that finds another release current has been superseded, and
/// exits rather than serving an environment the current release's daemon is about to serve.
fn hold_the_start(
    running: &Running,
    paths: &HostPaths,
    environment: &kr_ipc::paths::EnvironmentPaths,
) -> Result<Option<kr_ipc::install::StoreLock>, Box<dyn std::error::Error>> {
    let (Some(store), Some(release)) = (running.store(), running.release()) else {
        return Ok(None);
    };
    let held = store.lock_start()?;
    match store.current()? {
        Some(current) if current == *release => {}
        Some(current) => {
            return Err(format!(
                "this daemon is of release {release}, and this host's current release is \
                 {current}: that release's daemon serves this host, started through {}",
                store.stable(kr_ipc::install::Program::Controller).display()
            )
            .into());
        }
        None => {
            return Err(format!(
                "this daemon is of release {release}, and the store at {} names no current release",
                store.root().display()
            )
            .into());
        }
    }
    store.record_roots(paths.runtime_root(), paths.state_root())?;
    // And where this daemon reads its configuration document, which its variables decide: an
    // update looks there for a document its target cannot read, also when the daemon has stopped.
    store.record_document(
        environment.environment_id(),
        &kr_worker::config::document_path(environment),
    )?;
    Ok(Some(held))
}

fn default_worker_program() -> PathBuf {
    // This daemon's own release's worker: it sits beside this executable in every packaged layout,
    // and a daemon of an installed release starts the worker of that release, never the one an
    // update has made current since.
    kr_ipc::install::this_process().map_or_else(
        |_| PathBuf::from("kr-worker"),
        |running| running.own(kr_ipc::install::Program::Worker),
    )
}
