//! Section 27's stress run: fifty sessions with sustained output and attached views, on a real host.
//!
//! The daemon runs in this process, and every session is a real worker process with a real shell in
//! a real pseudo-terminal, started the way the daemon starts them. Each of the fifty sessions runs a
//! program that writes terminal output at a steady rate as its shell's foreground command, which is
//! what a session running a build or an agent looks like to the host, and each has a view attached
//! that reads everything it is sent.
//!
//! While that runs, for a fixed window, this measures:
//!
//! * memory: every process's resident size, sampled through the window, with the product's own
//!   processes (the daemon and the workers) apart from the applications (the shells and their
//!   programs), and the whole product with the plugin host serving a fixture package beside them;
//! * processor: each process's processor time over the window, by kind, and what the adoption
//!   watch costs while a command holds the terminal, from two probe sessions that differ only in
//!   that;
//! * queue bounds: an observer that stops reading one session is told to resynchronise and, once
//!   it resubscribes, receives output again, while every other view keeps receiving;
//! * input latency with KR-PERF-001's method: single-byte writes to an echoing session, each timed
//!   to the echo arriving back at the client.
//!
//! Each figure is recorded in `kr-perf-stress.md` under `KR_TEST_ARTIFACTS_DIR`, headed by the
//! identifier it bears on, before anything is asserted. Nothing runs the description model here,
//! and the whole-product record says so.
//!
//! The worker and the plugin host are the release build's own programs, found beside this test in
//! the build directory, so the workspace's release profile is built first; `scripts/bench-all.sh`
//! does that and runs this. Every program is copied to the internal disk before it is started, and
//! every directory a session or a program uses is there too.
//!
//! Unix only: the sessions run a POSIX shell.

#![cfg(unix)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use kr_controller::supervision::{
    DetachedSupervisor, JobRetirement, LaunchOutcome, ServiceLaunch, WorkerSupervisor,
};
use kr_ipc::paths::{Endpoint, EnvironmentPaths};
use kr_perf::{process, record};
use kr_plugin_sdk::digest::PayloadDigest;
use kr_plugin_sdk::identity::PluginIdentity;
use kr_plugin_sdk::version::PackageVersion;
use kr_plugin_service::client::{PluginClient, RegistrationNo, Under, new_binding_id};
use kr_plugin_service::error::ServiceError;
use kr_plugin_service::launcher::{
    self, HostFence, HostJobRetirement, HostLaunchPlan, HostStartOutcome, HostSupervisor,
};
use kr_plugin_service::protocol::{ComponentSource, HostProtocol};
use kr_plugin_service::vocabulary::{
    BindingActivity, BindingFacts, ScopedSourceEvent, SourceProvenance,
};
use kr_protocol::envelope::ControlFrame;
use kr_protocol::identity::ProcessStartIdentity;
use kr_protocol::ids::{PluginId, RepositoryGeneration, SessionId, SourceEventHandle};
use kr_protocol::recovery::{OutputEvent, ResyncReason, ResyncRequired};
use kr_protocol::session::{SessionState, ShellMode};

#[path = "stress_harness/mod.rs"]
mod stress_harness;

use stress_harness::{
    Host, KEYSTROKES, LIVENESS, Options, Processes, Reader, Run, View, attach_probe, listed,
    median, percentile, root_and_worker, stage, teardown, within, write_keystrokes,
};

/// How many sessions section 27's stress run names.
const SESSIONS: usize = 50;

/// What each session's program writes, in bytes a second.
const RATE: u64 = 32 * 1024;

/// What the session the slow observer is attached to writes, in bytes a second: enough to fill the
/// observer's send queue well inside the window.
const FAST_RATE: u64 = 512 * 1024;

/// How long the figures are taken over.
const WINDOW: Duration = Duration::from_secs(120);

/// How often memory and every view's progress are read through the window.
const SAMPLE: Duration = Duration::from_secs(5);

/// The bound section 27 puts on the ninety-fifth percentile of added input latency.
const P95_BOUND: Duration = Duration::from_millis(5);

/// The bound section 27 puts on the ninety-ninth percentile.
const P99_BOUND: Duration = Duration::from_millis(15);

/// The most the whole keystroke measurement may take: attaching, waiting for the root program to
/// read and its opening output to stop, and the keystrokes themselves.
const KEYSTROKES_BOUND: Duration = Duration::from_secs(3 * LIVENESS.as_secs());

/// How many bytes a view has to have read before its session counts as writing: more than a
/// prompt and a typed command make.
const WRITING: u64 = 16 * 1024;

/// How many times one process group is enumerated to time what a look costs.
const LOOKS: u32 = 20;

/// The record this measurement's figures are kept in.
const RECORD: &str = "kr-perf-stress.md";

/// The fixture package the plugin host serves.
const COMPONENT: &str = "well-behaved";

/// The result of a call that acts under a registration, read as that registration's own: an answer
/// or a failure that carries another number is the registration's end.
trait Checked<T> {
    fn under(self, number: RegistrationNo) -> Result<T, ServiceError>;
}

impl<T> Checked<T> for Result<Under<T>, Under<ServiceError>> {
    fn under(self, number: RegistrationNo) -> Result<T, ServiceError> {
        match self {
            Ok(answer) => answer
                .checked(number)
                .ok_or(ServiceError::RegistrationEnded),
            Err(failure) => Err(failure
                .checked(number)
                .unwrap_or(ServiceError::RegistrationEnded)),
        }
    }
}

/// A size for a person to read: kibibytes below a mebibyte, mebibytes from there.
fn size(bytes: u64) -> String {
    if bytes < 1024 * 1024 {
        return format!("{} KiB", bytes.div_ceil(1024));
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "a figure for a person to read, far inside f64's exact range"
    )]
    let value = bytes as f64 / (1024.0 * 1024.0);
    format!("{value:.1} MiB")
}

/// A rate over `over`, in mebibytes a second, for a person to read.
fn per_second(bytes: u64, over: Duration) -> String {
    #[expect(
        clippy::cast_precision_loss,
        reason = "a figure for a person to read, far inside f64's exact range"
    )]
    let rate = bytes as f64 / over.as_secs_f64() / (1024.0 * 1024.0);
    format!("{rate:.2} MiB a second")
}

fn milliseconds(duration: Duration) -> String {
    format!("{:.3} ms", duration.as_secs_f64() * 1000.0)
}

/// The plugin host, serving one binding of the fixture package.
struct PluginHost {
    /// The identifier and start the plugin host's descriptor recorded.
    identity: ProcessStartIdentity,
    pid: u32,
    label: String,
    _client: PluginClient,
    _fence: HostFence,
}

/// The directory the plugin host files its compiled components in, under its environment's state
/// directory.
const PLUGIN_CACHE_DIRECTORY: &str = "plugin-cache";

/// What the plugin host says of the compiled components it holds, read from its own health answer,
/// and what its compiled-code cache takes on disk, read from the directory.
#[derive(Clone, Copy, Debug)]
struct CacheAccount {
    /// How many bindings are live in the host.
    live_bindings: u64,
    /// How many compiled components the host holds in memory.
    components: u64,
    /// How many bytes of compiled artefact those components were made from.
    artefact_bytes: u64,
    /// How many bytes the cache's directory holds.
    on_disk_bytes: u64,
}

impl CacheAccount {
    /// Whether the account shows a host serving a compiled component: every figure is one a
    /// reading that failed to find the host's account would not have.
    fn shows_a_serving_host(&self) -> bool {
        self.live_bindings >= 1
            && self.components >= 1
            && self.artefact_bytes > 0
            && self.on_disk_bytes > 0
    }
}

/// The bytes of every file under `directory`.
fn directory_bytes(directory: &Path) -> Result<u64, String> {
    let mut total = 0;
    for entry in std::fs::read_dir(directory)
        .map_err(|error| format!("the directory {}: {error}", directory.display()))?
    {
        let entry =
            entry.map_err(|error| format!("an entry of {}: {error}", directory.display()))?;
        let kind = entry
            .file_type()
            .map_err(|error| format!("the kind of {}: {error}", entry.path().display()))?;
        total += if kind.is_dir() {
            directory_bytes(&entry.path())?
        } else {
            entry
                .metadata()
                .map_err(|error| format!("the size of {}: {error}", entry.path().display()))?
                .len()
        };
    }
    Ok(total)
}

/// The supervisor the plugin host is started through: the host tree's own, so the tree's teardown
/// counts it among what it ends. It keeps the job's label, which its retirement needs.
struct Supervised {
    inner: Box<dyn WorkerSupervisor>,
    label: Arc<Mutex<Option<String>>>,
}

impl HostSupervisor for Supervised {
    fn start(&self, plan: &HostLaunchPlan) -> HostStartOutcome {
        let launch = ServiceLaunch {
            label: plan.label.clone(),
            program: plan.program.clone(),
            arguments: plan.arguments.clone(),
            jobs_directory: plan.jobs_directory.clone(),
            working_directory: plan.working_directory.clone(),
        };
        *self.label.lock().unwrap_or_else(PoisonError::into_inner) = Some(plan.label.clone());
        match self.inner.start_service(&launch) {
            LaunchOutcome::Started(identity) => HostStartOutcome::Started(identity),
            LaunchOutcome::NotStarted { detail } => HostStartOutcome::NotStarted { detail },
            LaunchOutcome::Uncertain { detail, pid } => HostStartOutcome::Uncertain { detail, pid },
        }
    }

    fn retire(&self, jobs_directory: &Path, label: &str) -> HostJobRetirement {
        match kr_controller::supervision::retire_service_job(jobs_directory, label) {
            JobRetirement::Gone => HostJobRetirement::Gone,
            JobRetirement::StillRunning => HostJobRetirement::StillRunning,
            JobRetirement::Unsettled(detail) => HostJobRetirement::Unsettled(detail),
        }
    }
}

impl PluginHost {
    /// Starts the plugin host with the fixture package installed and a binding of it answering, or
    /// says why it cannot be measured here.
    async fn start(host: &Host) -> Result<Result<(Self, String), String>, String> {
        let component = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/plugins/components/build")
            .join(format!("{COMPONENT}.wasm"));
        let Ok(wasm) = std::fs::read(&component) else {
            let reason = format!(
                "the fixture package is not built at {}; scripts/build-plugin-fixtures.sh builds it",
                component.display()
            );
            return if std::env::var("KR_REQUIRE_PLUGIN_FIXTURES").is_ok_and(|value| value == "1") {
                Err(reason)
            } else {
                Ok(Err(reason))
            };
        };
        let environment = host.temp.environment();
        // Owner-only: the plugin host refuses a packages directory anybody else could write to.
        let packages = environment.state_dir().join("packages");
        kr_ipc::paths::create_private_directory(&packages)
            .map_err(|error| format!("the packages directory: {error}"))?;
        let installed = packages.join(format!("{COMPONENT}.wasm"));
        std::fs::write(&installed, &wasm)
            .map_err(|error| format!("the fixture package is installed: {error}"))?;
        let source = ComponentSource {
            path: installed.display().to_string(),
            digest: PayloadDigest::of(&wasm),
            bytes: wasm.len() as u64,
        };
        let label = Arc::new(Mutex::new(None));
        let supervisor: Arc<dyn HostSupervisor> = Arc::new(Supervised {
            inner: host.temp.supervisor(Box::new(DetachedSupervisor::new())),
            label: Arc::clone(&label),
        });
        let (descriptor, fence) = launcher::start(
            &environment,
            HostProtocol::V3,
            &host.plugin_host,
            &packages,
            &supervisor,
            LIVENESS,
        )
        .await
        .map_err(|error| format!("the plugin host did not start: {error}"))?;
        let identity = descriptor.process_start_identity.clone();
        let pid = u32::try_from(identity.pid.get())
            .map_err(|_| "the plugin host's process identifier".to_owned())?;
        let label = label
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .unwrap_or_default();
        let client = within("the plugin host's first connection", async {
            loop {
                if let Ok(client) = PluginClient::connect(&environment).await {
                    return Ok(client);
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await;
        let client = match client {
            Ok(client) => client,
            Err(failure) => {
                end_plugin_host(&environment, &identity, &label);
                return Err(failure);
            }
        };
        let started = Self {
            identity,
            pid,
            label,
            _client: client,
            _fence: fence,
        };
        // Whatever fails from here, the plugin host this started is ended before the failure is
        // reported.
        if let Err(failure) = started.serve_the_fixture(&source).await {
            started.end(&environment);
            return Err(failure);
        }
        Ok(Ok((
            started,
            format!(
                "the fixture package {COMPONENT}, one binding registered, sent eight events and answering"
            ),
        )))
    }

    /// Registers one binding of the fixture package, sends it eight events and has it answer a
    /// snapshot, each call bounded.
    async fn serve_the_fixture(&self, source: &ComponentSource) -> Result<(), String> {
        let binding = new_binding_id();
        let plugin_id = PluginId::new(format!("kalareach/{COMPONENT}"))
            .map_err(|error| format!("a plugin identifier: {error}"))?;
        let identity = PluginIdentity::new(
            plugin_id,
            PackageVersion::parse("1.0.0").map_err(|error| format!("a version: {error}"))?,
            source.digest,
            RepositoryGeneration::new(1),
        );
        let facts = BindingFacts {
            plugin_id: format!("kalareach/{COMPONENT}"),
            binding_revision: 1,
            activity: BindingActivity::Running,
            thread_id: None,
            turn_id: None,
            updated_at_ms: 0,
            held_rights: Vec::new(),
        };
        let number = within("the fixture package's binding", async {
            self._client
                .register(binding, &identity, &facts, "/bin/sh", source)
                .await
                .map(|registered| registered.number)
                .map_err(|error| format!("the fixture package's binding: {error}"))
        })
        .await?;
        for index in 0..8 {
            let handle = SourceEventHandle::new(format!("se-{index}"))
                .map_err(|error| format!("an event handle: {error}"))?;
            let event = ScopedSourceEvent::new(
                handle,
                SourceProvenance::TerminalScrape,
                0,
                None,
                b"output".to_vec(),
            );
            within("an event for the binding", async {
                self._client
                    .deliver(binding, number, &event)
                    .await
                    .under(number)
                    .map(|_| ())
                    .map_err(|error| format!("an event for the binding: {error}"))
            })
            .await?;
        }
        let answered = within("the binding's snapshot", async {
            self._client
                .snapshot(binding, number, Duration::from_secs(5))
                .await
                .under(number)
                .map_err(|error| format!("the binding's snapshot: {error}"))
        })
        .await?
        .answered();
        if answered {
            Ok(())
        } else {
            Err("the fixture package's binding did not answer a snapshot".to_owned())
        }
    }

    /// Reads the host's account of what it holds, through the connection this run registered its
    /// binding on, and the size of its compiled-code cache on disk.
    async fn account(&self, environment: &EnvironmentPaths) -> Result<CacheAccount, String> {
        let health = within("the plugin host's health", async {
            self._client
                .health()
                .await
                .map_err(|error| format!("the plugin host's health: {error}"))
        })
        .await?;
        Ok(CacheAccount {
            live_bindings: health.live_bindings,
            components: health.resident_components,
            artefact_bytes: health.resident_bytes,
            on_disk_bytes: directory_bytes(&environment.state_dir().join(PLUGIN_CACHE_DIRECTORY))?,
        })
    }

    /// Ends the plugin host, and what the service manager keeps of it.
    fn end(self, environment: &EnvironmentPaths) {
        end_plugin_host(environment, &self.identity, &self.label);
    }
}

/// Ends a plugin host by the identifier and start this run recorded, so that a process that has
/// taken the host's number since is left alone, waiting up to ten seconds for the host to go, and
/// retires its job and its descriptor.
fn end_plugin_host(environment: &EnvironmentPaths, identity: &ProcessStartIdentity, label: &str) {
    let _ = kr_ipc::identity::stop_process(identity, kr_ipc::identity::Stop::Kill);
    let deadline = Instant::now() + Duration::from_secs(10);
    if let Ok(pid) = u32::try_from(identity.pid.get()) {
        while process::running(pid)
            && kr_ipc::identity::process_state(identity) == kr_ipc::identity::ProcessState::Running
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    let _ = kr_controller::supervision::retire_service_job(&environment.jobs_dir(), label);
    let _ = launcher::retire_descriptor(environment, &HostProtocol::V3);
}

/// What the assertions are made on, once everything this run started has been ended.
struct Figures {
    samples: Vec<Duration>,
    resync: Option<ResyncReason>,
    resumed: bool,
    stalled: Vec<String>,
    failed_views: Vec<String>,
    not_live: Vec<SessionId>,
    /// The plugin host's account of its compiled components at the end of the window: none when no
    /// host was serving, and the reason when the account could not be read.
    plugin_cache: Option<Result<CacheAccount, String>>,
}

/// Section 27's stress run.
///
/// KR-PERF-003, for the part that the whole-product report includes the shared plugin service and
/// its compiled caches while the service is active: the run starts the plugin host with a binding
/// of a compiled component, reads the host's account of what it holds through its health answer and
/// the size of its cache on disk, prints them in the whole-product record beside the host's
/// resident size, and asserts that the account was read and shows a compiled component. The idle
/// bound and the report with adapters and the description model active are not shown here.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "runs for several minutes by design; scripts/bench-all.sh runs it"]
async fn fifty_sessions_with_sustained_output() {
    let host = stage(Options {
        writer: Path::new(env!("CARGO_BIN_EXE_kr-perf-writer")),
        shell_packages: None,
    })
    .await
    .expect("the host is staged")
    .start()
    .await
    .expect("the daemon starts");
    let mut run = Run::default();
    let mut plugin_host = None;
    let measured = stress(&host, &mut run, &mut plugin_host).await;
    // The plugin host first, then the sessions, whether or not the measurement finished.
    if let Some(plugin) = plugin_host.take() {
        plugin.end(&host.temp.environment());
    }
    let ended = run.end(&host, None).await;
    let figures = measured.unwrap_or_else(|failure| panic!("the measurement: {failure}"));
    ended.unwrap_or_else(|failure| panic!("what this measurement started: {failure}"));

    let p95 = percentile(&figures.samples, 0.95);
    let p99 = percentile(&figures.samples, 0.99);
    // A host that served has an account that says so: the figures are read from it, so a report that
    // left them out, or read the wrong place, fails here and does not only omit them.
    if let Some(account) = &figures.plugin_cache {
        let account = account
            .as_ref()
            .unwrap_or_else(|failure| panic!("the plugin host's account was not read: {failure}"));
        assert!(
            account.shows_a_serving_host(),
            "the plugin host served a binding of a compiled component, and its account shows it: \
             {account:?}"
        );
    }
    assert!(
        figures.not_live.is_empty(),
        "every session was still live at the end of the window: {:?} were not",
        figures.not_live
    );
    assert!(
        figures.failed_views.is_empty(),
        "every reading view kept its connection: {:?}",
        figures.failed_views
    );
    assert!(
        figures.stalled.is_empty(),
        "every reading view received output in every interval: {:?}",
        figures.stalled
    );
    assert_eq!(
        figures.resync,
        Some(ResyncReason::SendQueueFull),
        "the observer that stopped reading was told to resynchronise because its queue was full"
    );
    assert!(
        figures.resumed,
        "the observer received output again once it had resubscribed"
    );
    assert!(
        p95 < P95_BOUND && p99 < P99_BOUND,
        "input latency under the stress is within section 27's bounds: p95 {p95:?}, p99 {p99:?}"
    );
    let _ = &host.controller;
}

#[expect(
    clippy::too_many_lines,
    reason = "one measurement, read top to bottom in the order it is taken"
)]
async fn stress(
    host: &Host,
    run: &mut Run,
    plugin_host: &mut Option<PluginHost>,
) -> Result<Figures, String> {
    // The sessions: fifty that write, one the keystrokes go to, and the two probes.
    let shell = "/bin/sh";
    let mut writing = Vec::with_capacity(SESSIONS);
    for _ in 0..SESSIONS {
        writing.push(run.create(host, ShellMode::NativeCompat, shell).await?);
    }
    let echo_root = host.echo_root.display().to_string();
    let echoing = run
        .create(host, ShellMode::NativeCompat, &echo_root)
        .await?;
    let at_prompt = run.create(host, ShellMode::NativeCompat, shell).await?;
    let holding = run.create(host, ShellMode::NativeCompat, shell).await?;

    // Each writing session is given its program by a view that then reads everything it is sent.
    let mut readers = Vec::with_capacity(SESSIONS);
    for (index, created) in writing.iter().enumerate() {
        let rate = if index == 0 { FAST_RATE } else { RATE };
        let mut view = View::attach(host, created, true).await?;
        view.type_in(format!("'{}' {rate}\n", host.writer.display()).as_bytes())
            .await?;
        readers.push(Reader::spawn(view));
    }
    // The probes differ only in whether a command holds the terminal.
    let prompt_view = View::attach(host, &at_prompt, true).await?;
    let mut holding_view = View::attach(host, &holding, true).await?;
    holding_view.type_in(b"sleep 100000\n").await?;

    let deadline = Instant::now() + LIVENESS;
    loop {
        let quiet: Vec<usize> = (0..readers.len())
            .filter(|&index| readers[index].bytes() < WRITING)
            .collect();
        if quiet.is_empty() {
            break;
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "sessions {quiet:?} had not started writing {LIVENESS:?} after being told to"
            ));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    // Every process, by what it is.
    let mut processes = Processes::default();
    for created in &writing {
        let (shell, worker) = root_and_worker(created)?;
        let programs = process::children_of(shell);
        if programs.is_empty() {
            return Err(format!("shell {shell} runs no program"));
        }
        processes.workers.push(worker);
        processes.applications.push(shell);
        processes.applications.extend(programs.iter().copied());
        if processes.foreground_group.is_none() {
            processes.foreground_group = programs.first().copied();
        }
    }
    for created in [&echoing, &at_prompt, &holding] {
        let (root, worker) = root_and_worker(created)?;
        processes.other_workers.push(worker);
        processes.applications.push(root);
        processes.applications.extend(process::children_of(root));
    }
    processes.at_prompt = root_and_worker(&at_prompt)?.1;
    processes.holding = root_and_worker(&holding)?.1;

    // The plugin host, serving a fixture package beside the sessions.
    let plugin = PluginHost::start(host).await?;
    let (plugin_pid, serving) = match plugin {
        Ok((started, serving)) => {
            let pid = started.pid;
            *plugin_host = Some(started);
            (Some(pid), serving)
        }
        Err(reason) => (None, format!("not measured: {reason}")),
    };

    // The observer that stops reading, on the session that writes fastest.
    let slow = View::attach(host, &writing[0], false).await?;

    // The window.
    let all = processes.all(plugin_pid);
    let window = record::Window::open();
    let started = Instant::now();
    let spent_before = process::processor_seconds(&all)?;
    let mut resident_peak: BTreeMap<u32, u64> = BTreeMap::new();
    let mut product_peak = 0_u64;
    let mut host_peak = 0_u64;
    let mut last_resident = BTreeMap::new();
    let mut previous: Vec<u64> = readers.iter().map(Reader::bytes).collect();
    let received_at_start = previous.clone();
    let mut least = u64::MAX;
    let mut stalled = Vec::new();
    let mut latency: Option<std::thread::JoinHandle<Result<_, String>>> = None;
    while started.elapsed() < WINDOW {
        tokio::time::sleep(SAMPLE.min(WINDOW.saturating_sub(started.elapsed()))).await;
        let resident = process::resident_kib(&all)?;
        let product: u64 = processes
            .product()
            .filter_map(|pid| resident.get(&pid))
            .sum();
        product_peak = product_peak.max(product);
        host_peak = host_peak.max(resident.values().sum());
        for (&pid, &kib) in &resident {
            let peak = resident_peak.entry(pid).or_default();
            *peak = (*peak).max(kib);
        }
        last_resident = resident;
        for (index, reader) in readers.iter().enumerate() {
            let now = reader.bytes();
            let gained = now.saturating_sub(previous[index]);
            least = least.min(gained);
            if gained == 0 {
                stalled.push(format!(
                    "session {index} received nothing in the {SAMPLE:?} before {:.0} s",
                    started.elapsed().as_secs_f64()
                ));
            }
            previous[index] = now;
        }
        // The keystrokes, a quarter of the way in, on a runtime of their own so that nothing this
        // process does for the reading views is in their figure.
        if latency.is_none() && started.elapsed() >= WINDOW / 4 {
            let endpoint = Endpoint::from_path(
                echoing
                    .endpoint
                    .as_ref()
                    .ok_or_else(|| "the echoing session has an endpoint".to_owned())?,
            )
            .map_err(|error| format!("the echoing session's endpoint: {error}"))?;
            let target = host.target(echoing.session.session_id);
            let session_id = echoing.session.session_id;
            latency = Some(std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|error| format!("a runtime for the keystrokes: {error}"))?
                    .block_on(async {
                        tokio::time::timeout(KEYSTROKES_BOUND, async {
                            let mut probe = attach_probe(endpoint, target, session_id).await?;
                            // Opened inside the stress window, whose processor figure the work
                            // that reads a host's speed would be part of.
                            let window = record::Window::open_without_speed();
                            let samples = write_keystrokes(&mut probe, None).await?;
                            Ok::<_, String>((samples, window.close()))
                        })
                        .await
                        .map_err(|_| {
                            format!("the keystrokes did not finish within {KEYSTROKES_BOUND:?}")
                        })?
                    })
            }));
        }
    }
    let elapsed = started.elapsed();
    let spent_after = process::processor_seconds(&all)?;
    let conditions = window.close();
    let received: Vec<u64> = readers.iter().map(Reader::bytes).collect();
    // The thread bounds its own measurement. The wait for it is bounded too, and never blocks on
    // it: a thread still running at the deadline is left behind, so cleanup runs and this runtime
    // can shut down whatever the thread does.
    let (samples, keystroke_conditions) = match latency {
        Some(handle) => {
            let deadline = Instant::now() + KEYSTROKES_BOUND;
            while !handle.is_finished() {
                if Instant::now() >= deadline {
                    return Err(format!(
                        "the keystrokes' thread did not end within {KEYSTROKES_BOUND:?}"
                    ));
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            handle
                .join()
                .map_err(|_| "the keystrokes' thread panicked".to_owned())??
        }
        None => return Err("the keystrokes never started".to_owned()),
    };

    // What one look through a foreground's processes costs on this host now, as the adoption
    // watch would read it, timed by enumerating one writing session's foreground group.
    // The processor time is this thread's own where the platform keeps it per thread; elsewhere the
    // wall time is given, which bounds it from above.
    let look = processes.foreground_group.map(|group| {
        let spent_before = process::thread_processor_seconds();
        let timed = Instant::now();
        let mut read = 0;
        for _ in 0..LOOKS {
            read = kr_ipc::identity::processes_in_group(group).map_or(0, |found| found.len());
        }
        let wall = timed.elapsed() / LOOKS;
        let processor = spent_before
            .zip(process::thread_processor_seconds())
            .map(|(before, after)| Duration::from_secs_f64((after - before).max(0.0)) / LOOKS);
        (wall, processor, read)
    });
    let on_host = process::count().unwrap_or_default();

    // Every session still live, and every reading view still reading.
    let not_live: Vec<SessionId> = {
        let listed = within("the daemon's session list", listed(&host.daemon()?, false)).await?;
        run.sessions
            .iter()
            .copied()
            .filter(|session_id| {
                !listed
                    .iter()
                    .any(|(listed, state)| listed == session_id && *state == SessionState::Live)
            })
            .collect()
    };
    let failed_views: Vec<String> = readers
        .iter()
        .enumerate()
        .filter_map(|(index, reader)| {
            reader
                .progress
                .ended
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
                .map(|ended| format!("session {index}: {ended}"))
        })
        .collect();
    let resyncs: u64 = readers
        .iter()
        .map(|reader| reader.progress.resyncs.load(Ordering::Relaxed))
        .sum();

    // The observer that stopped reading reads what it was sent, finds the marker, and resubscribes.
    let mut slow = slow;
    let mut unread = 0_u64;
    let mut marker: Option<ResyncRequired> = None;
    let deadline = Instant::now() + LIVENESS;
    while marker.is_none() && Instant::now() < deadline {
        let left = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(left, slow.client.recv()).await {
            Ok(Ok(ControlFrame::Notification(notification))) => {
                match notification.event_type.as_str() {
                    "session.output" => {
                        if let Ok(event) = notification.payload.to_typed::<OutputEvent>() {
                            unread += event.bytes.as_slice().len() as u64;
                        }
                    }
                    "session.resync" => {
                        marker = notification.payload.to_typed::<ResyncRequired>().ok();
                    }
                    _ => {}
                }
            }
            Ok(Ok(_)) => {}
            Ok(Err(_)) | Err(_) => break,
        }
    }
    let mut resumed_in = None;
    if let Some(marker) = &marker {
        let asked = Instant::now();
        slow.subscribe().await?;
        let deadline = asked + LIVENESS;
        while resumed_in.is_none() && Instant::now() < deadline {
            let left = deadline.saturating_duration_since(Instant::now());
            match tokio::time::timeout(left, slow.client.recv()).await {
                Ok(Ok(ControlFrame::Notification(notification)))
                    if notification.event_type.as_str() == "session.output" =>
                {
                    if let Ok(event) = notification.payload.to_typed::<OutputEvent>()
                        && event.cursor.get() >= marker.cursor.get()
                        && !event.bytes.as_slice().is_empty()
                    {
                        resumed_in = Some(asked.elapsed());
                    }
                }
                Ok(Ok(_)) => {}
                Ok(Err(_)) | Err(_) => break,
            }
        }
    }
    drop(slow);
    drop(prompt_view);
    drop(holding_view);

    // The figures.
    let spent = |pid: u32| -> f64 {
        spent_after.get(&pid).copied().unwrap_or_default()
            - spent_before.get(&pid).copied().unwrap_or_default()
    };
    let window_seconds = elapsed.as_secs_f64();
    let cores = |seconds: f64| seconds / window_seconds;
    let in_workers: f64 = processes.workers.iter().map(|&pid| spent(pid)).sum();
    let mut per_worker: Vec<f64> = processes.workers.iter().map(|&pid| spent(pid)).collect();
    per_worker.sort_by(f64::total_cmp);
    let in_applications: f64 = processes.applications.iter().map(|&pid| spent(pid)).sum();
    let in_this_process = spent(std::process::id());
    let watch = (spent(processes.holding) - spent(processes.at_prompt)) / window_seconds;
    let offered = (SESSIONS as u64 - 1) * RATE + FAST_RATE;
    let delivered: u64 = received
        .iter()
        .zip(&received_at_start)
        .map(|(now, before)| now - before)
        .sum();
    let mut worker_peaks: Vec<u64> = processes
        .workers
        .iter()
        .filter_map(|pid| resident_peak.get(pid).copied())
        .collect();
    let slow_worker_peak = resident_peak
        .get(&processes.workers[0])
        .copied()
        .unwrap_or_default();
    let median_worker_peak = median(&mut worker_peaks);
    let largest_worker_peak = worker_peaks.last().copied().unwrap_or_default();
    let applications_now: u64 = processes
        .applications
        .iter()
        .filter_map(|pid| last_resident.get(pid))
        .sum();
    let this_process_now = last_resident
        .get(&std::process::id())
        .copied()
        .unwrap_or_default();
    let workers_now: u64 = processes
        .workers
        .iter()
        .chain(processes.other_workers.iter())
        .filter_map(|pid| last_resident.get(pid))
        .sum();
    let plugin_now = plugin_pid.and_then(|pid| last_resident.get(&pid).copied());
    let plugin_cache = match plugin_host.as_ref() {
        Some(plugin) => Some(plugin.account(&host.temp.environment()).await),
        None => None,
    };
    let host_now: u64 = last_resident.values().sum();
    let kib = |value: u64| size(value * 1024);
    let configuration = format!(
        "{SESSIONS} sessions, each a shell whose foreground command writes terminal output at a \
         steady rate, {} a second in one and {} in each of the others, each with a view reading \
         everything it is sent; beside them a session the keystrokes go to and two probe sessions; \
         the figures are taken over {:.0} s",
        size(FAST_RATE),
        size(RATE),
        window_seconds
    );

    let p95 = percentile(&samples, 0.95);
    let p99 = percentile(&samples, 0.99);
    let mut lines = keystroke_conditions.lines();
    lines.push(format!(
        "  measurement       {KEYSTROKES} single-byte writes from a client on the session's own \
         local socket, each timed to the byte arriving back at that client after the application \
         echoed it, as KR-PERF-001 is measured, taken while {configuration}"
    ));
    lines.push(format!(
        "  samples           {}: median {}, p95 {}, p99 {}, worst {}",
        samples.len(),
        milliseconds(percentile(&samples, 0.5)),
        milliseconds(p95),
        milliseconds(p99),
        milliseconds(samples.last().copied().unwrap_or_default())
    ));
    lines.push(format!(
        "  target            p95 below {} and p99 below {}",
        milliseconds(P95_BOUND),
        milliseconds(P99_BOUND)
    ));
    lines.push(format!(
        "  verdict           {}",
        if samples.len() == KEYSTROKES && p95 < P95_BOUND && p99 < P99_BOUND {
            "the target is met under the stress on this host"
        } else {
            "the target is not met under the stress on this host"
        }
    ));
    record::report(
        RECORD,
        "KR-PERF-001 input latency under the 50-session stress",
        &lines,
    );

    let mut lines = conditions.lines();
    lines.push(format!("  measurement       {configuration}"));
    lines.push(format!(
        "  output            {} a second offered by the programs, {} delivered to the views; \
         {resyncs} resynchronisations of reading views",
        size(offered),
        per_second(delivered, elapsed)
    ));
    lines.push(format!(
        "  processor         the writing sessions' workers {:.3} of one core in all ({:.4} the \
         median worker, {:.4} the busiest); every session's shell and program {:.3}; this process \
         {:.3}, which is the daemon and also every reading view's client end",
        cores(in_workers),
        cores(
            per_worker
                .get(per_worker.len() / 2)
                .copied()
                .unwrap_or_default()
        ),
        cores(per_worker.last().copied().unwrap_or_default()),
        cores(in_applications),
        cores(in_this_process)
    ));
    lines.push(format!(
        "  adoption watch    a command holding the terminal costs {:.3} ms of processor a second \
         in one worker (the probe whose shell runs a command, less the probe at its prompt), {:.4} \
         of one core across the {SESSIONS} sessions; the workers here hold no connectors, so the \
         watch never reads through the foreground's processes",
        watch * 1000.0,
        watch * SESSIONS as f64
    ));
    lines.push(match look {
        Some((wall, processor, read)) => {
            // Four looks a second in each session: the share of one core that would take.
            let cores = |each: Duration| each.as_secs_f64() * 4.0 * SESSIONS as f64;
            let spent = match processor {
                Some(processor) => format!(
                    "{} of processor time ({} of wall time); a worker that holds a connector \
                     reads it four times a second while a command has the terminal, which in each \
                     of {SESSIONS} sessions would take {:.3} of one core",
                    milliseconds(processor),
                    milliseconds(wall),
                    cores(processor)
                ),
                None => format!(
                    "{} of wall time, which bounds its processor time from above; a worker that \
                     holds a connector reads it four times a second while a command has the \
                     terminal, which in each of {SESSIONS} sessions would take at most {:.3} of \
                     one core",
                    milliseconds(wall),
                    cores(wall)
                ),
            };
            format!(
                "  a look's reading  enumerating one foreground group ({read} process{}) takes \
                 {spent}, with {on_host} processes on the host",
                if read == 1 { "" } else { "es" }
            )
        }
        None => "  a look's reading  not read: no writing session's program was found".to_owned(),
    });
    lines.push(format!(
        "  resident          peak {} for the daemon and the workers ({} the median writing \
         session's worker, {} the largest), sampled every {:.0} s; the shells and their programs \
         {} at the end",
        kib(product_peak),
        kib(median_worker_peak),
        kib(largest_worker_peak),
        SAMPLE.as_secs_f64(),
        kib(applications_now)
    ));
    lines.push(
        "  bound             section 27 sets none for the stress run; KR-PERF-003's bounds are \
         for the idle configuration"
            .to_owned(),
    );
    record::report(
        RECORD,
        "KR-PERF-003 host resources under the 50-session stress",
        &lines,
    );

    let mut lines = conditions.lines();
    lines.push(format!(
        "  measurement       every process of the product and of the sessions it hosts, at the end \
         of the stress window, and no other process on the machine: {configuration}"
    ));
    lines.push(format!(
        "  resident          {} in all, peak {}: this process (the daemon and the views' client \
         ends) {}, workers {}, shells and programs {}, plugin host {}",
        kib(host_now),
        kib(host_peak),
        kib(this_process_now),
        kib(workers_now),
        kib(applications_now),
        plugin_now.map_or_else(|| "not running".to_owned(), kib)
    ));
    lines.push(format!("  plugin host       {serving}"));
    lines.push(format!(
        "  compiled cache    {}",
        match &plugin_cache {
            Some(Ok(account)) => format!(
                "the host holds {} compiled component{} in memory, made from {} of compiled \
                 artefact, for {} live binding{}; the cache's directory holds {} on disk (the \
                 host's own account, read through its health answer)",
                account.components,
                if account.components == 1 { "" } else { "s" },
                size(account.artefact_bytes),
                account.live_bindings,
                if account.live_bindings == 1 { "" } else { "s" },
                size(account.on_disk_bytes)
            ),
            Some(Err(reason)) => format!("not read: {reason}"),
            None => "not running".to_owned(),
        }
    ));
    lines.push("  description model not active in this run".to_owned());
    lines.push(
        "  bound             section 27 asks for this figure to be reported and sets no bound on it"
            .to_owned(),
    );
    record::report(
        RECORD,
        "KR-PERF-003 whole product with the plugin host serving, under the 50-session stress",
        &lines,
    );

    let resynchronised = marker.as_ref().map(|marker| marker.reason);
    let mut lines = conditions.lines();
    lines.push(format!(
        "  measurement       an observer attached to the session writing {} a second reads \
         nothing for the whole window, while {configuration}",
        size(FAST_RATE)
    ));
    lines.push(format!(
        "  observer          {}",
        match (&marker, resumed_in) {
            (Some(marker), Some(resumed)) => format!(
                "told to resynchronise ({:?}) after {} it had not read; it resubscribed and \
                 received output again {} later",
                marker.reason,
                size(unread),
                milliseconds(resumed)
            ),
            (Some(marker), None) => format!(
                "told to resynchronise ({:?}) after {} it had not read, and received no output \
                 after it resubscribed",
                marker.reason,
                size(unread)
            ),
            (None, _) => format!(
                "never told to resynchronise, after {} it had not read",
                size(unread)
            ),
        }
    ));
    lines.push(format!(
        "  everyone else     {}; the observed session's own reading view received {}",
        if stalled.is_empty() {
            format!(
                "every reading view received output in every {:.0} s interval, the least any \
                 received in one being {}",
                SAMPLE.as_secs_f64(),
                size(least)
            )
        } else {
            format!(
                "{} intervals in which a view received nothing",
                stalled.len()
            )
        },
        per_second(received[0] - received_at_start[0], elapsed)
    ));
    lines.push(format!(
        "  queue bound       the observer's worker peaked at {}, the median writing session's \
         worker at {}; a worker holds at most 8 MiB for a view before it resynchronises it",
        kib(slow_worker_peak),
        kib(median_worker_peak)
    ));
    lines.push(format!(
        "  verdict           {}",
        if resynchronised == Some(ResyncReason::SendQueueFull)
            && resumed_in.is_some()
            && stalled.is_empty()
            && failed_views.is_empty()
        {
            "the target is met: the slow observer resynchronised and stalled no one"
        } else {
            "the target is not met"
        }
    ));
    record::report(
        RECORD,
        "KR-PERF-007 a slow observer under the 50-session stress",
        &lines,
    );

    drop(readers);
    Ok(Figures {
        samples,
        resync: resynchronised,
        resumed: resumed_in.is_some(),
        stalled,
        failed_views,
        not_live,
        plugin_cache,
    })
}

/// A process this case starts to stand where a plugin host stood. It is a program that only waits.
fn stand_in_process() -> std::process::Child {
    std::process::Command::new("/bin/sleep")
        .arg("600")
        .spawn()
        .expect("a stand-in process starts")
}

/// Writes a descriptor where the launcher publishes one, so that a case can see it retired.
fn published_descriptor(environment: &EnvironmentPaths) -> PathBuf {
    let path = launcher::descriptor_path(environment, &HostProtocol::V3);
    std::fs::create_dir_all(path.parent().expect("the descriptor has a directory"))
        .expect("the descriptor's directory is made");
    std::fs::write(&path, b"{}").expect("the descriptor is written");
    path
}

/// Ending a plugin host whose number a different process now holds leaves that process running,
/// and still retires the host's descriptor.
///
/// It signals a process, so it runs only where the process table is the job's own, and the
/// process it signals at worst is the one this case started.
#[test]
#[ignore = "signals a process; runs only in a process namespace of its own"]
fn ending_a_plugin_host_leaves_a_process_that_took_its_number_alone() {
    let tree = teardown::Tree::create().without_service_manager();
    let environment = tree.environment();
    let descriptor = published_descriptor(&environment);
    let mut stranger = stand_in_process();
    let read = kr_ipc::identity::process_start_identity(stranger.id())
        .expect("the stand-in's identity is read");
    // What the descriptor recorded of the host that has gone: the same number, another start.
    let recorded =
        ProcessStartIdentity::new(read.pid.get(), read.source, read.start_value.get() + 1);

    end_plugin_host(&environment, &recorded, "not-a-job");

    let alive = process::running(stranger.id());
    let retired = !descriptor.exists();
    stranger.kill().expect("the stand-in is ended");
    stranger.wait().expect("the stand-in is collected");
    assert!(
        alive,
        "ending a host by a recorded identity must leave a process that holds its number alone"
    );
    assert!(retired, "the host's descriptor is retired all the same");
}

/// Ending a plugin host ends the process whose identifier and start were recorded, and retires its
/// descriptor.
///
/// It signals a process, so it runs only where the process table is the job's own, and the
/// process it signals is the one this case started.
#[test]
#[ignore = "signals a process; runs only in a process namespace of its own"]
fn ending_a_plugin_host_ends_the_process_it_recorded() {
    let tree = teardown::Tree::create().without_service_manager();
    let environment = tree.environment();
    let descriptor = published_descriptor(&environment);
    let mut host = stand_in_process();
    let recorded = kr_ipc::identity::process_start_identity(host.id())
        .expect("the stand-in's identity is read");

    end_plugin_host(&environment, &recorded, "not-a-job");

    // Collecting the stand-in answers only once it has ended.
    let ended = host
        .try_wait()
        .expect("the stand-in's state is read")
        .is_some();
    if !ended {
        host.kill().expect("the stand-in is ended");
        host.wait().expect("the stand-in is collected");
    }
    assert!(ended, "ending a host by its recorded identity ends it");
    assert!(!descriptor.exists(), "the host's descriptor is retired");
}
