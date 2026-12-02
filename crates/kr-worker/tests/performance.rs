//! What the host costs when nothing is happening, and how long it takes to become usable.
//!
//! These are measurements, not unit tests, so they are ignored by default: one of them runs for
//! five minutes by design, because the requirement it measures is stated as a five-minute average.
//! `scripts/performance.sh` builds a release profile and runs them.
//!
//! Every measurement states its conditions in its own output. A number without the conditions it
//! was taken under is not evidence, and a condition this build cannot yet meet is named rather than
//! quietly left out.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use kr_controller::service::{Controller, ControllerSetup};
#[cfg(not(windows))]
use kr_controller::supervision::DetachedSupervisor;
use kr_crypto::store::{StoreSelection, open_store_in};
use kr_ipc::client::LocalClient;
use kr_ipc::endpoint::Listener;
use kr_ipc::testing::started_environment::StartedEnvironment;
use kr_ipc::verify::ControllerIdentity;
use kr_protocol::attachment::{AttachMode, AttachmentCapability, SessionAttachParams};
use kr_protocol::envelope::ActionTarget;
use kr_protocol::ids::{ActionId, BuildId, EnvironmentId, SessionEpoch, SessionId};
use kr_protocol::local::LocalClientKind;
use kr_protocol::method::Method;
use kr_protocol::recovery::{EventStream, EventsSubscribeParams};
use kr_protocol::scalars::{CanonicalSet, Nullable};
use kr_protocol::session::{
    Dimensions, Presentation, SessionCreateParams, SessionCreateResult, ShellMode,
};

#[path = "../../kr-controller/tests/teardown/mod.rs"]
#[allow(
    clippy::disallowed_methods,
    reason = "the shared teardown says its progress on the test's own error output"
)]
mod teardown;

#[path = "../../../tests/perf/src/record.rs"]
mod record;

/// What the idle group holds, a page of a file counted once, which only Linux's page map gives.
#[cfg(target_os = "linux")]
#[path = "../../../tests/perf/src/memory.rs"]
#[allow(
    dead_code,
    reason = "the harness's own checks use the parts of the reader that the idle measurement does not"
)]
mod memory;

/// The record this suite's figures are kept in, under `KR_TEST_ARTIFACTS_DIR`.
const RECORD: &str = "kr-worker-performance.md";

/// How many idle sessions the memory requirement names.
const IDLE_SESSIONS: usize = 20;

/// How many attached views the memory requirement names.
const ATTACHED_VIEWS: usize = 32;

/// The whole-host resident bound the requirement names, in kibibytes. On Linux it is held by the
/// memory the group holds, each resident page counted once for the group; elsewhere, where no
/// reader of that figure is found without a privileged port, by the sum of the resident sizes, which
/// is never below it.
const RESIDENT_BOUND_KIB: u64 = 500 * 1024;

/// Where the memory the twenty session workers hold stands on a 64-processor Linux host, in
/// kibibytes: the first figure of the session workers on the `by class` line, each resident page
/// counted once for the class. The level is 121,268 KiB, the first of two readings of the sources
/// as they stand (121,268 and 121,004 KiB), taken in one job beside two readings of the same
/// sources with the attention page's receipt read left out (119,040 and 118,896 KiB, a mean of
/// 118,968 KiB). It is 5,419 KiB above the level before. About 3,100 KiB of that is the growth of
/// other changes since the level before, which the readings with the receipt read left out show;
/// about 2,200 KiB is the one-time cost of each worker's first read of its receipt records, about
/// 100 kB of private memory in each of the twenty workers. The growth of a worker's private memory
/// in 100 seconds of idle is about the same with the read and without it in the four paired
/// readings (22 and 24 kB with it, 19 and 21 kB without it); in the other readings at this head it
/// was 22 to 41 kB.
/// A growth of private memory in a worker shows in it once for each of the twenty workers. See
/// [`WORKERS_HELD_ALARM_STEP_KIB`].
///
/// The level before was 115,849 KiB, read on 2026-11-26 at the commit that completes the input
/// lane, on top of commit 1f65b491bd, in 10 valid readings of that one commit, each of which said
/// `1 passed` or `1 failed` by an alarm alone: 115,436 to 116,640 KiB, a spread of 1,204 KiB and a
/// mean of 115,849 KiB. A reading is low when the memory the group holds is under 168,000 KiB,
/// which is where mapped pages were taken back (the file pages of the worker program and of the
/// test program read lower in the same readings); none of the 10 was low (the group held 178,236
/// to 179,572 KiB), and a low reading stays out of every mean. It was 4,463 KiB above the level
/// before it: main's own readings rose by about 1,500 to 2,500 KiB after that level was set, and
/// the input lane added about 2,000 to 3,000 KiB more, about 100 to 150 KiB of private memory in
/// each of the twenty workers. The growth is not traced to a commit.
///
/// The level before that was 111,386 KiB, read on 2026-11-16 at commit 3ace455c69 in 13 valid
/// readings of that one commit, each of which said `1 passed` or `1 failed` by an alarm alone:
/// 110,816 to 111,892 KiB, a spread of 1,076 KiB and a mean of 111,386 KiB; none of the 13 was low.
/// Across the 25 normal readings (those 13, and 12 rows from the verifications of 12 earlier
/// commits made from 2026-11-12 to 2026-11-15, one batch of commits verified together having two
/// verifications of two commits, 6efe9e867b and 4edf69f761; two further commits read low and are
/// kept out) the figure spanned 1,284 KiB, where the sum spanned 13,932 KiB over 21 of them.
/// Main's later readings on
/// the same machine, with the level at 111,386 KiB: 112,840 KiB at commit 40c0b885d1, 113,832 KiB
/// at commit 931d1229e4 and 108,400 KiB at commit 280664f5ed (its group figure, 168,464 KiB, was
/// just above the line of a low reading).
const WORKERS_HELD_RECORDED_KIB: u64 = 121_268;

/// How far the session workers' held figure may rise above [`WORKERS_HELD_RECORDED_KIB`] before the
/// idle measurement fails, so that a ruling is asked for. The step is 4,096 KiB: 205 KiB of private
/// memory in each of the twenty workers, and more than three times the 1,284 KiB spread of the 25
/// normal readings. At the level before, 115,849 KiB, the step was also more than three times the
/// 1,204 KiB spread of its 10 readings (3,612 KiB). The failure is an alarm that what the workers
/// hold has grown, and no reading of the requirement, which the figure that counts each resident
/// page once for the group holds. A low reading is no alarm: only a rise is. This figure and the
/// program's size are chosen because they point at the place of a growth; a newly set margin of
/// 10,240 KiB on the sum would also have passed the 25 normal readings.
const WORKERS_HELD_ALARM_STEP_KIB: u64 = 4 * 1024;

/// The size on disk of the worker program, in kibibytes: the length of the file the daemon starts
/// each worker from, divided by 1,024 and rounded down, as `scripts/worker-size.sh` prints a size.
/// The level is 38,356 KiB. It was measured by one build method, the release build of the test
/// program that this case belongs to, which builds the worker program this case reads, at the
/// commit of the level before and at the head that sets this level: 37,761 KiB at that commit and
/// 38,356 KiB at this head, a gain of about 600 KiB on disk across many changes (`.text` 235 KiB,
/// `.gcc_except_table` 63, `.eh_frame` 38, `.rodata` 24, `.rela.dyn` 20, and about 200 KiB in
/// sections not listed here). The figure of the level before was read on another tree, whose code
/// differs from the main-line commit's; this build reads 37,761 KiB at the main-line commit that
/// records it.
///
/// The level before was 37,467 KiB, read on a 64-processor Linux machine on 2026-11-25, on the
/// `worker file` line of the verification of each commit: the program is 37,022 KiB at commit
/// 931d1229e4 and 37,467 KiB at the commit that completes the input lane. The code of the
/// workspace build's program grew by 223 KiB between the two, read from the `worker code` line of
/// that build, which is another build of the same sources: kr_worker 56 KiB, core 37, alloc 30,
/// kr_protocol 23, tokio 23 and ciborium 9.
///
/// The level before that was 36,800 KiB, read on a 64-processor Linux machine on 2026-11-22 at
/// commit ec97fa24b3: the program that the idle test's build leaves is 37,682,992 bytes, one file,
/// which is 36,799 KiB rounded down; the level was set at 36,800 KiB. The program is 1,174,072
/// bytes larger than the one the same build left at commit 85164cab77, 36,508,920 bytes.
///
/// The level before that was 35,328 KiB (36,176,328 bytes, one file), read on a 64-processor Linux
/// machine on 2026-11-16: in the 8 of the 13 valid readings of commit 3ace455c69 whose runs
/// recorded the file's hash, and in 4 runs of commit 2bc513d435, which differs from it in this test
/// file, the guide and a comment of `scripts/performance.sh`: a spread of 0 KiB and a mean of
/// 35,328 KiB. A size has no low reading, because no reclaim of mapped pages moves it. The
/// `worker size` line that `scripts/performance.sh` prints before the case is read from the program
/// that `cargo build --workspace` leaves, which is another build of the same sources: 35,101 KiB at
/// commit 3ace455c69, 227 KiB less than this file then. Its sections show where the workspace
/// build grew, and not this file's; the `worker file` line prints the figure the alarm reads. See
/// [`WORKER_SIZE_ALARM_STEP_KIB`].
const WORKER_SIZE_RECORDED_KIB: u64 = 38_356;

/// How far the worker program's size may rise above [`WORKER_SIZE_RECORDED_KIB`] before the idle
/// measurement fails, so that a ruling is asked for. The step is 512 KiB, more than twice the 236
/// KiB by which the workspace build's size on disk rose from the earliest of the 12 verification
/// rows (34,865 KiB, 2026-11-12) to commit 3ace455c69 (35,101 KiB). Ordinary growth reaches the step
/// in time, on purpose: it is the place where someone looks at what the program gained, in the
/// sections of the `worker size` line, and moves the recorded level by a ruling. The failure is no
/// reading of the requirement. A smaller program is no alarm: only a rise is.
const WORKER_SIZE_ALARM_STEP_KIB: u64 = 512;

/// The processor bound the requirement names: a fraction of one core, averaged.
const IDLE_CORE_FRACTION: f64 = 0.01;

/// How long the processor average is taken over.
const IDLE_WINDOW: Duration = Duration::from_secs(5 * 60);

/// The bound the attach requirement names.
const ATTACH_BOUND: Duration = Duration::from_millis(500);

struct Host {
    /// The host tree, which ends every worker its daemon started before it goes.
    temp: teardown::Tree,
    /// The environment's scheduled task, through which a Windows daemon here starts each worker.
    /// Declared after the tree, so it is removed once the tree has ended what was started.
    #[cfg(windows)]
    _task: kr_controller::supervision::windows::testing::TestTask,
    worker: PathBuf,
    environment_id: EnvironmentId,
    controller: Arc<Controller>,
}

async fn host() -> Host {
    let temp = teardown::Tree::create();
    let environment = temp.environment();
    let environment_id = temp.environment_id();
    // On the internal disk, because a process a service manager launches is its own identity to
    // the operating system and one that reaches a removable volume prompts the person at the
    // machine. Started once here, where nothing is measured, so the operating system's check of a
    // new executable is in no timing below.
    let worker = temp.root().join(if cfg!(windows) {
        "kr-worker.exe"
    } else {
        "kr-worker"
    });
    kr_ipc::testing::place_and_start_once(
        std::path::Path::new(env!("CARGO_BIN_EXE_kr-worker")),
        &worker,
        &["--version"],
    );
    // On Windows the daemon runs inside `cargo test`'s job, which kills its members when it closes
    // and forbids breakaway, so each worker is started through the environment's scheduled task,
    // whose starter creates it outside that job. Elsewhere a detached process of the daemon's own.
    #[cfg(windows)]
    let task = kr_controller::supervision::windows::testing::TestTask::register(
        &environment,
        &kr_controller::supervision::windows::testing::built_binary("kr-controller")
            .unwrap_or_else(|missing| panic!("{missing}")),
    )
    .unwrap_or_else(|failure| panic!("the environment's task: {failure}"));
    #[cfg(windows)]
    let platform_supervisor: Box<dyn kr_controller::supervision::WorkerSupervisor> =
        task.product_supervisor(&environment);
    #[cfg(not(windows))]
    let platform_supervisor: Box<dyn kr_controller::supervision::WorkerSupervisor> =
        Box::new(DetachedSupervisor::new());
    let secrets = environment.secrets_dir();
    let controller = Controller::start(ControllerSetup {
        paths: environment.clone(),
        environment_id,
        identity: Box::new(move || {
            let store = open_store_in(&secrets).expect("a secret store");
            Ok(
                ControllerIdentity::open(store.store.as_ref(), environment_id, false)
                    .expect("an identity"),
            )
        }),
        secret_store: StoreSelection::File,
        boot_identity: kr_ipc::identity::boot_identity().expect("a boot identity"),
        supervisor: temp.supervisor(platform_supervisor),
        worker_program: worker.clone(),
        build_id: build(),
        release: "0".to_owned(),
        shell_packages: None,
        terminal: Box::new(kr_controller::supervision::NoTerminal),
    })
    .await
    .expect("the daemon starts");
    // Its sessions run a login shell: they are given a home inside the tree, not the person's.
    controller.set_host_environment(StartedEnvironment::within(temp.root()).host_variables());
    let rendezvous = Listener::bind(&environment.rendezvous_endpoint().expect("an endpoint"))
        .expect("binds the rendezvous");
    let clients = Listener::bind(&environment.controller_endpoint().expect("an endpoint"))
        .expect("binds the client endpoint");
    tokio::spawn(Arc::clone(&controller).serve_rendezvous(rendezvous));
    tokio::spawn(Arc::clone(&controller).serve_clients(clients));
    Host {
        temp,
        #[cfg(windows)]
        _task: task,
        worker,
        environment_id,
        controller,
    }
}

fn build() -> BuildId {
    BuildId::new("kr-perf/0").expect("a build identifier")
}

/// What a measurement is responsible for closing.
///
/// A create the daemon answered names a session. A create whose answer was lost names nothing yet,
/// and what it may have made is exactly what nobody else will close, so the request itself stays
/// here until the daemon is asked again and says what it made. The whole request, not the
/// identifier alone: section 23 de-duplicates on the payload, the freshness window included, so
/// only the original request is the exact duplicate the host answers with its recorded outcome.
#[derive(Default)]
struct Owned {
    sessions: Vec<SessionCreateResult>,
    unresolved: Vec<kr_protocol::envelope::MutationRequest>,
}

/// Creates one session, recording what it owns, or says why it could not be created.
///
/// Nothing here panics. A measurement that panicked part way through would leave every session it
/// had already made running, so each step reports its failure and the caller closes what it owns
/// before it reports anything.
async fn create(host: &Host, owned: &mut Owned) -> Result<SessionCreateResult, String> {
    let (mut client, request) = compose(host).await?;
    admit(host, owned, &mut client, request).await
}

/// Opens a connection and composes the create it will send.
///
/// Composed on the connection that sends it, because a first admission quotes the freshness window
/// that connection holds. Every later send of it is a repeat rather than a first admission, which
/// is the only reason it may travel over another connection.
async fn compose(
    host: &Host,
) -> Result<(LocalClient, kr_protocol::envelope::MutationRequest), String> {
    compose_params(host, &create_params(host)).await
}

/// Opens a connection and composes the create of a session with the given parameters.
async fn compose_params(
    host: &Host,
    params: &SessionCreateParams,
) -> Result<(LocalClient, kr_protocol::envelope::MutationRequest), String> {
    let endpoint = host
        .temp
        .environment()
        .controller_endpoint()
        .map_err(|error| format!("the daemon's endpoint: {error}"))?;
    let mut client = LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
        .await
        .map_err(|error| format!("connect to the daemon: {error}"))?;
    let request = client
        .compose(
            Method::SessionCreate,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget::environment(host.environment_id),
            params,
        )
        .await
        .map_err(|error| format!("compose the create: {error}"))?;
    Ok((client, request))
}

/// Sends a create the daemon has not admitted yet, and records what this run then owns.
///
/// The request goes into the record before the call, because the moment it is on the wire is the
/// moment it can have made something, and it comes out again **only** when the daemon names the
/// session it made. Nothing else settles it: an answer that is an error is not proof that nothing
/// was created - the daemon can start a worker, take its readiness and then fail to read its
/// summary - and a run that released the request there would leave that session running.
async fn admit(
    host: &Host,
    owned: &mut Owned,
    client: &mut LocalClient,
    request: kr_protocol::envelope::MutationRequest,
) -> Result<SessionCreateResult, String> {
    let action = request.action_id;
    owned.unresolved.push(request.clone());
    let asked = match client.repeat(&request).await {
        Ok(Ok(value)) => value
            .to_typed()
            .map_err(|error| format!("the create result: {error}")),
        Ok(Err(error)) => Err(format!("the daemon's answer: {error}")),
        // The answer was lost. Whether the session exists is exactly what asking again settles, and
        // asking again is what cleanup does with the request this run is holding.
        Err(error) => ask_create(host, &request, CREATE_ATTEMPTS)
            .await
            .map_err(|failure| format!("the create call: {error}; and asking again: {failure}")),
    };
    match asked {
        Ok(created) => {
            owned.unresolved.retain(|held| held.action_id != action);
            owned.sessions.push(created.clone());
            Ok(created)
        }
        Err(failure) => Err(failure),
    }
}

/// The session every measurement creates.
fn create_params(host: &Host) -> SessionCreateParams {
    SessionCreateParams {
        environment_id: host.environment_id,
        presentation: Presentation::Attach,
        shell: Nullable::some(kr_worker::testing::posix_shell()),
        shell_mode: ShellMode::NativeCompat,
        cwd: Nullable::some(host.temp.root().display().to_string()),
        dimensions: Nullable::null(),
        worker_profile: kr_protocol::identity::WorkerProfile::HeadlessUser,
        palette: Nullable::null(),
        environment_snapshot: vec![kr_protocol::session::EnvironmentVariable {
            name: "PATH".to_owned(),
            value: "/usr/bin:/bin".to_owned(),
        }]
        .into_iter()
        .chain(StartedEnvironment::within(host.temp.root()).snapshot_home())
        .collect(),
        launch_profile: kr_protocol::session::LaunchProfile::default(),
        terminal: Nullable::null(),
    }
}

/// Sends a request the daemon has already admitted, again, until it answers with what that made.
///
/// The request goes exactly as it was composed, over whichever connection this can open. That is
/// what makes a repeat an exact duplicate rather than a new first admission: the daemon holds the
/// payload digest of what it admitted, the freshness window is part of that payload, and only the
/// original request still matches it.
///
/// **Only an answer that names a session settles anything.** A repeat asks about an action the
/// daemon has already taken, so a refusal says nothing about what that action made: the daemon
/// checks current authority before it looks for a retained action, and the answer it builds for one
/// is read from the live worker, which can be unreachable for a moment. Every other outcome
/// therefore leaves the request owned, and the run reports what it could not account for.
async fn ask_create(
    host: &Host,
    request: &kr_protocol::envelope::MutationRequest,
    attempts: usize,
) -> Result<SessionCreateResult, String> {
    let endpoint = host
        .temp
        .environment()
        .controller_endpoint()
        .map_err(|error| format!("the daemon's endpoint: {error}"))?;
    let mut failure = String::new();
    for _ in 0..attempts {
        let mut client = match LocalClient::connect(&endpoint, LocalClientKind::Cli, build()).await
        {
            Ok(client) => client,
            Err(error) => {
                failure = format!("connect to the daemon: {error}");
                continue;
            }
        };
        match client.repeat(request).await {
            Ok(Ok(value)) => {
                return value
                    .to_typed()
                    .map_err(|error| format!("the create result: {error}"));
            }
            Ok(Err(error)) => failure = format!("the daemon's answer: {error}"),
            // The answer was lost. Whether the session exists is exactly what asking again settles.
            Err(error) => failure = format!("the create call: {error}"),
        }
    }
    Err(failure)
}

/// How many times cleanup asks the daemon what this environment holds before it gives up.
const LIST_ATTEMPTS: usize = 5;

/// How many times a measurement asks for the same create before it gives up.
///
/// The identifier does not change between them, so this is one create being asked about rather
/// than several being made.
const CREATE_ATTEMPTS: usize = 3;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_create_whose_answer_was_lost_is_closed_by_the_run_that_asked_for_it() {
    // A measurement owns a session from the moment it asks for one, not from the moment it is told
    // about it. The daemon's list is not enough on its own: a worker it momentarily cannot read is
    // absent from it, and the session would outlive the run that made it. What the run keeps is the
    // request, because section 23 de-duplicates on the payload and the freshness window is part of
    // it: only the original request is the exact duplicate the daemon answers with what it made.
    let host = host().await;
    let endpoint = host
        .temp
        .environment()
        .controller_endpoint()
        .expect("the daemon's endpoint");
    let mut owned = Owned::default();

    let (mut client, request) = compose(&host).await.expect("composes a create");
    let made = admit(&host, &mut owned, &mut client, request.clone())
        .await
        .expect("the create succeeds");
    assert!(
        !made.deduplicated,
        "the first send is the one that made the session"
    );
    assert!(
        owned.unresolved.is_empty(),
        "a create the daemon named leaves nothing hanging"
    );

    // An answer that is *not* a session leaves the request owned, whichever send it came from. The
    // refusal here is one this test can produce - the same identifier with a different payload -
    // and it stands for the one it cannot: a daemon that started a worker, took its readiness and
    // then failed to read its summary answers with an error about a session that exists.
    let different = client
        .compose(
            Method::SessionCreate,
            request.action_id,
            ActionTarget::environment(host.environment_id),
            &SessionCreateParams {
                cwd: Nullable::some(host.temp.root().join("elsewhere").display().to_string()),
                ..create_params(&host)
            },
        )
        .await
        .expect("composes the same identifier with another payload");
    let refused = admit(&host, &mut owned, &mut client, different)
        .await
        .expect_err("the daemon refuses a reused identifier");
    assert_eq!(
        owned.unresolved.len(),
        1,
        "and the run keeps the request rather than concluding that nothing was made: {refused}"
    );
    owned.unresolved.clear();
    drop(client);

    // From here the run behaves as though the first answer never arrived: it holds the request and
    // nothing else. Sending it again, on another connection, is what cleanup does.
    let again = ask_create(&host, &request, CREATE_ATTEMPTS)
        .await
        .unwrap_or_else(|failure| panic!("the daemon answers the exact duplicate: {failure}"));
    assert_eq!(
        again.session.session_id, made.session.session_id,
        "one request, one session, whichever connection asks about it"
    );
    assert!(
        again.deduplicated,
        "and the daemon says it is the one it recorded rather than a second launch"
    );

    // So a run that holds only the request closes what that request made.
    let mut holding = Owned::default();
    holding.unresolved.push(request);
    close_all(&host, &holding)
        .await
        .expect("closes what the run owns");
    assert!(
        list_sessions(&endpoint, host.environment_id)
            .await
            .expect("the daemon's session list")
            .is_empty(),
        "the run leaves no session of its own running"
    );
    let _ = host.controller;
    let _ = host.worker;
}

/// Returns the resident size of a process, in kibibytes.
///
/// A reading this host could not take is not zero. Treating it as zero would make the total smaller
/// than the truth, and a measurement that can only be wrong downwards is not evidence.
fn resident_kib(pid: u32) -> Result<u64, String> {
    let output = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()
        .map_err(|error| format!("read the process table: {error}"))?;
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse()
        .map_err(|_| format!("the kernel reports process {pid}'s resident size"))
}

/// Returns the processor time a process has used, in seconds.
///
/// A reading this host could not take is not zero here either. A process the kernel will not name,
/// or a field it does not write the way this reads it, would otherwise be counted as having used
/// nothing, which is the one direction a resource measurement must never be wrong in.
///
/// Linux keeps the count in clock ticks, the process's `utime` and `stime` in `/proc/<pid>/stat`,
/// and that is what is read there. Its `ps` prints processor time in whole seconds, and every
/// process the idle measurement reads spends well under a second in its window, so two `ps`
/// readings of any of them are the same and their difference is zero whatever the process did.
#[cfg(target_os = "linux")]
fn processor_seconds(pid: u32) -> Result<f64, String> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .map_err(|error| format!("read process {pid}'s status: {error}"))?;
    // The second field is the command name in parentheses, and a name can hold spaces and
    // parentheses of its own, so the fields are counted from after the last parenthesis. The
    // first of them is the line's third field.
    let fields: Vec<&str> = status
        .rsplit_once(')')
        .map(|(_, rest)| rest.split_whitespace().collect())
        .ok_or_else(|| format!("process {pid}'s status names no command: `{status}`"))?;
    let ticks = |field: usize, name: &str| -> Result<u64, String> {
        fields
            .get(field - 3)
            .and_then(|value| value.parse().ok())
            .ok_or_else(|| format!("process {pid}'s status has no {name}: `{status}`"))
    };
    let used = ticks(14, "user time")? + ticks(15, "system time")?;
    Ok(used as f64 / rustix::param::clock_ticks_per_second() as f64)
}

/// Returns the processor time a process has used, in seconds.
///
/// A reading this host could not take is not zero here either. A process the kernel will not name,
/// or a column it does not print the way this reads it, would otherwise be counted as having used
/// nothing, which is the one direction a resource measurement must never be wrong in.
///
/// Outside Linux `ps` prints processor time to a hundredth of a second, and that is what is read.
#[cfg(not(target_os = "linux"))]
fn processor_seconds(pid: u32) -> Result<f64, String> {
    let output = std::process::Command::new("ps")
        .args(["-o", "time=", "-p", &pid.to_string()])
        .output()
        .map_err(|error| format!("read the process table: {error}"))?;
    // `ps` prints processor time as `[[dd-]hh:]mm:ss`, with a fraction of a second where the
    // platform's own column carries one.
    let text = String::from_utf8_lossy(&output.stdout);
    let text = text.trim();
    if text.is_empty() {
        return Err(format!("the kernel reports process {pid}'s processor time"));
    }
    // A day field is scaled differently from the fields below it, and nothing this measurement
    // starts is a day old, so it is refused rather than read as another sixty of something.
    if text.contains('-') {
        return Err(format!(
            "process {pid} reports a processor time of `{text}`, which this reading does not cover"
        ));
    }
    let mut seconds = 0.0;
    for part in text.split(':') {
        let part: f64 = part
            .trim()
            .parse()
            .map_err(|_| format!("process {pid} reports a processor time of `{text}`"))?;
        seconds = seconds * 60.0 + part;
    }
    Ok(seconds)
}

/// Set in the environment of the process the processor-time regression starts, which makes that
/// process the one that spends the time.
#[cfg(unix)]
const SPENDER: &str = "KR_PERF_SPENDER";

/// How much processor time that process spends before it is read.
///
/// Less than a second on purpose: it is the size of what each process the idle measurement reads
/// spends in its window, and a reading in whole seconds reads it as none.
#[cfg(unix)]
const SPENT: Duration = Duration::from_millis(400);

/// How far a reading may be from what the process spent: the coarsest unit a platform counts
/// processor time in is a clock tick, a hundredth of a second, and this allows several.
#[cfg(unix)]
const READING_TOLERANCE: f64 = 0.05;

/// How long the spending process has from its start to its exit: every wait on it ends by then,
/// and one still running is stopped and the test fails.
#[cfg(unix)]
const SPENDER_LIMIT: Duration = Duration::from_secs(60);

/// A process that spent a fraction of a second of processor time is read as having spent it.
///
/// The idle measurement is the difference of two readings of each process five minutes apart, and
/// each of them spends well under a second in that time. A reading that rounds that away turns
/// every difference into zero, which meets the bound without measuring anything. So this test
/// starts a copy of its own binary that spends [`SPENT`] by its own processor clock, says how much
/// it spent and waits, and reads it the way the measurement does.
#[cfg(unix)]
#[test]
fn a_process_that_spends_processor_time_is_read_as_spending_it() {
    use std::io::BufRead as _;

    if std::env::var_os(SPENDER).is_some() {
        spend_and_wait();
        return;
    }
    let this = std::env::current_exe().expect("this test's own binary");
    let deadline = std::time::Instant::now() + SPENDER_LIMIT;
    let mut spender = std::process::Command::new(this)
        .args([
            "--exact",
            "a_process_that_spends_processor_time_is_read_as_spending_it",
            "--nocapture",
            "--test-threads",
            "1",
        ])
        .env(SPENDER, "1")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("the spending process starts");
    // Its output is read on a thread of its own, to the end, so that nothing it writes on its way
    // out fails. Every wait on it ends at the one deadline: what it says, its exit, and so the
    // reader, which ends with its output.
    let output = spender.stdout.take().expect("its output");
    let (saying, said) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut output = std::io::BufReader::new(output);
        let mut line = String::new();
        while output.read_line(&mut line).unwrap_or(0) > 0 {
            if let Some(nanoseconds) = line
                .trim()
                .strip_prefix("spent ")
                .and_then(|nanoseconds| nanoseconds.parse::<u64>().ok())
            {
                let _ = saying.send(nanoseconds);
            }
            line.clear();
        }
    });
    let said = said.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()));
    let read = said.is_ok().then(|| processor_seconds(spender.id()));
    // Its input closing is what lets it end; one that has not ended by the deadline is stopped.
    drop(spender.stdin.take());
    let ended = loop {
        match spender.try_wait() {
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(None) | Err(_) => break false,
            Ok(Some(_)) => break true,
        }
    };
    if !ended {
        let _ = spender.kill();
        let _ = spender.wait();
    }
    let _ = reader.join();

    assert!(
        ended,
        "the spending process ends within {SPENDER_LIMIT:?} of its start"
    );
    let said = said.expect("the spending process says what it spent");
    let spent = Duration::from_nanos(said).as_secs_f64();
    let read = read
        .expect("read once it said")
        .expect("the spending process's processor time is read");
    assert!(
        (read - spent).abs() <= READING_TOLERANCE,
        "a process that spent {spent:.3} s of processor time is read as having spent {read:.3} s"
    );
}

/// The spending process's part: spends [`SPENT`] of processor time, says how much it has spent in
/// all, and waits until its input closes, so that it is read while it is still running.
#[cfg(unix)]
fn spend_and_wait() {
    use std::io::{BufRead as _, Write as _};

    let spent = || {
        let clock = rustix::time::clock_gettime(rustix::time::ClockId::ProcessCPUTime);
        Duration::new(
            u64::try_from(clock.tv_sec).expect("a processor time"),
            u32::try_from(clock.tv_nsec).expect("a fraction of a second"),
        )
    };
    let mut spinning = 0_u64;
    while spent() < SPENT {
        spinning = std::hint::black_box(spinning.wrapping_add(1));
    }
    // On a line of its own: the harness has already begun a line for this test.
    let mut out = std::io::stdout().lock();
    let _ = write!(out, "\nspent {}\n", spent().as_nanos());
    let _ = out.flush();
    drop(out);
    let _ = std::io::stdin().lock().read_line(&mut String::new());
}

/// Takes one reading for every process, keeping which process it came from.
///
/// The totals are what the bounds are about, and a total that missed a bound says nothing about
/// where the cost is. This keeps the readings apart so the measurement can report both.
fn each<T>(
    pids: &[u32],
    daemon: u32,
    reading: impl Fn(u32) -> Result<T, String>,
) -> Result<Vec<(u32, T)>, String> {
    pids.iter()
        .copied()
        .chain(std::iter::once(daemon))
        .map(|pid| reading(pid).map(|value| (pid, value)))
        .collect()
}

/// Adds up one reading across every process, or says which one could not be taken.
fn total<T: std::iter::Sum>(
    pids: &[u32],
    daemon: u32,
    reading: impl Fn(u32) -> Result<T, String>,
) -> Result<T, String> {
    pids.iter()
        .copied()
        .chain(std::iter::once(daemon))
        .map(reading)
        .sum()
}

/// The two figures that each have an alarm on a rise.
struct Growth {
    /// What the session workers hold, in kibibytes: the first figure of the session workers on the
    /// `by class` line.
    workers_held_kib: u64,
    /// The size on disk of the worker program, in kibibytes.
    worker_size_kib: u64,
}

/// What the idle measurement established, and what its host was short of the reference host.
struct Idle {
    cores: f64,
    /// The sum of the processes' resident sizes, in kibibytes: a page that several processes map
    /// is counted for each of them. It is recorded and has no alarm, because it counts each
    /// worker's mapped pages of one program once for each worker. Over the 21 normal readings of
    /// builds whose worker program was nearly the same size it spread 13,932 KiB, more than the old
    /// step of 10,240 KiB, and the old line fired in 4 of 8 runs of one build and in 8 of 13 readings
    /// of commit 3ace455c69.
    sum: u64,
    /// What the group holds, in kibibytes, where this host can read it (Linux): each resident page
    /// counted once for the group, each page in swap, and what the reader's scan may have missed.
    /// Where it is read it is the figure the memory bound is held to.
    combined: Option<u64>,
    /// The figures the alarms watch, where this host can read them (Linux, where the memory the
    /// group holds is read by class). Elsewhere there is no alarm.
    growth: Option<Growth>,
    /// Each condition of the reference host this host can be shown not to meet. The processor
    /// figure is a claim about a reference host, so it is asserted only while this is empty; the
    /// memory bound is a size and is asserted on every host.
    shortfalls: Vec<String>,
}

impl Idle {
    fn new(cores: f64, sum: u64, combined: Option<u64>, conditions: &record::Conditions) -> Self {
        Self {
            cores,
            sum,
            combined,
            growth: None,
            shortfalls: conditions.shortfalls(),
        }
    }

    /// This measurement with the figures its alarms watch.
    fn watching(mut self, growth: Growth) -> Self {
        self.growth = Some(growth);
        self
    }

    /// The figure the memory bound is held to: what the group holds where that can be read, and
    /// the sum of the resident sizes, which is never below it, where it cannot.
    fn memory(&self) -> u64 {
        self.combined.unwrap_or(self.sum)
    }

    /// Where the sum stands in for what the group holds and is over the bound, the words that say
    /// the figure is the sum, which counts a shared page once for each process, so that it shows no
    /// miss of the requirement: Linux holds the bound to the figure that counts each page once.
    fn memory_not_shown(&self) -> Option<String> {
        (self.combined.is_none() && self.sum >= RESIDENT_BOUND_KIB).then(|| {
            format!(
                "not shown on this host: the sum of the resident sizes is {} KiB against \
                 {RESIDENT_BOUND_KIB} KiB and counts a shared page once for each process, and \
                 Linux holds the bound to what the group holds with each resident page counted \
                 once",
                self.sum
            )
        })
    }

    /// What each alarm that has fired says. An alarm is a rise of a figure past its recorded level
    /// by more than its step; a figure that reads low is none.
    fn alarms(&self) -> Vec<String> {
        let Some(growth) = &self.growth else {
            return Vec::new();
        };
        let mut said = Vec::new();
        if growth.workers_held_kib > WORKERS_HELD_RECORDED_KIB + WORKERS_HELD_ALARM_STEP_KIB {
            said.push(format!(
                "the memory the session workers hold is {} KiB, more than \
                 {WORKERS_HELD_ALARM_STEP_KIB} KiB above its recorded level of \
                 {WORKERS_HELD_RECORDED_KIB} KiB: a ruling is needed on whether what the workers \
                 hold has grown or the recorded level moves",
                growth.workers_held_kib
            ));
        }
        if growth.worker_size_kib > WORKER_SIZE_RECORDED_KIB + WORKER_SIZE_ALARM_STEP_KIB {
            said.push(format!(
                "the worker program is {} KiB on disk, more than {WORKER_SIZE_ALARM_STEP_KIB} KiB \
                 above its recorded level of {WORKER_SIZE_RECORDED_KIB} KiB: a ruling is needed on \
                 what the program gained and whether the recorded level moves",
                growth.worker_size_kib
            ));
        }
        said
    }

    /// The lines that say what the figures came to against the target, and what stood in the way
    /// of asserting it where something did, and a line for each alarm that fired.
    fn verdict(&self) -> Vec<String> {
        let mut lines = self.target_verdict();
        lines.extend(self.alarms().into_iter().map(|alarm| {
            format!(
                "  alarm             {alarm}; the measurement fails, the alarm is not the requirement, \
                 and the `by class` and `worker size` lines show where a growth is"
            )
        }));
        lines
    }

    /// The lines that say what the figures came to against the target.
    fn target_verdict(&self) -> Vec<String> {
        let inside = |figure: bool| if figure { "inside" } else { "outside" };
        let processor = self.cores < IDLE_CORE_FRACTION;
        let memory = self.memory() < RESIDENT_BOUND_KIB;
        if self.shortfalls.is_empty() {
            return vec![format!(
                "  verdict           {}",
                match self.memory_not_shown() {
                    Some(words) if processor => format!("resident memory is {words}"),
                    _ if processor && memory => "the target is met on this host".to_owned(),
                    _ => "the target is not met on this host".to_owned(),
                }
            )];
        }
        let mut lines = vec![format!(
            "  verdict           processor use is {} the target, with a condition missing, so it is \
             recorded and not asserted here; resident memory is {}",
            inside(processor),
            self.memory_not_shown().unwrap_or_else(|| format!(
                "{} the target, which is asserted on every host",
                inside(memory)
            ))
        )];
        for shortfall in &self.shortfalls {
            lines.push(format!("  condition missing {shortfall}"));
        }
        lines.push(
            "  conditions        not met, so the processor figure above is recorded and the target \
             is not asserted for it here; the target's evidence is the reference-host run in the \
             release acceptance record"
                .to_owned(),
        );
        lines
    }

    /// Holds the figures to the bounds that are asserted: the processor figure on a host with no
    /// shortfall, and the resident memory on every host, as the memory the group holds where that
    /// is read and as the sum of the resident sizes elsewhere.
    fn check(&self) -> Result<(), String> {
        if self.shortfalls.is_empty() && self.cores >= IDLE_CORE_FRACTION {
            return Err(format!(
                "idle processor use is under one per cent of a core: {:.5}",
                self.cores
            ));
        }
        if self.memory() >= RESIDENT_BOUND_KIB {
            return Err(format!(
                "idle resident memory is under {RESIDENT_BOUND_KIB} KiB{}: {} KiB",
                if self.combined.is_some() {
                    ", each resident page counted once for the group"
                } else {
                    ", as the sum of the resident sizes, which counts a shared page once for each \
                     process (Linux holds the bound to what the group holds with each resident \
                     page counted once)"
                },
                self.memory()
            ));
        }
        // The sum is no alarm: it counts the worker program once for each worker. What the session
        // workers hold and the size of the worker program move far less than the sum, so their rise
        // is put to a ruling here.
        let alarms = self.alarms();
        if !alarms.is_empty() {
            return Err(format!(
                "{}. This is an alarm and not the requirement, which is held to the memory the \
                 group holds with each resident page counted once: {} KiB against \
                 {RESIDENT_BOUND_KIB} KiB. The `by class` and `worker size` lines of the record \
                 show where a growth is",
                alarms.join("; and "),
                self.memory()
            ));
        }
        Ok(())
    }
}

/// A figure over the processor bound, which the idle measurement reads on shared virtual machines.
const OVER_THE_PROCESSOR_BOUND: f64 = 0.012;

/// A figure under the memory bound, as every runner reads it.
const UNDER_THE_MEMORY_BOUND_KIB: u64 = 360_000;

/// The idle processor figure is a claim about a reference host, so a host short of one
/// records the figure and names what it lacks rather than failing on it. Section 27's reference
/// host has four processors and 8 GiB.
#[test]
fn a_host_short_of_the_reference_host_records_the_idle_processor_figure_without_asserting_it() {
    let short = record::Conditions::supplied(3, 7 * 1024, None);
    let idle = Idle::new(
        OVER_THE_PROCESSOR_BOUND,
        UNDER_THE_MEMORY_BOUND_KIB,
        None,
        &short,
    );

    let lines = idle.verdict();
    assert!(
        lines[0].contains("processor use is outside the target"),
        "the figure over the bound is still recorded as outside it: {lines:#?}"
    );
    let missing = lines
        .iter()
        .filter(|line| line.starts_with("  condition missing "))
        .count();
    assert_eq!(
        missing, 2,
        "one line for the processors and one for the memory: {lines:#?}"
    );
    assert_eq!(
        idle.check(),
        Ok(()),
        "a host short of the reference host is not failed on the processor figure"
    );
}

/// Where nothing read falls short of the reference host, the idle processor target is asserted.
#[test]
fn a_host_with_no_shortfall_fails_an_idle_processor_figure_over_the_bound() {
    let reference = record::Conditions::supplied(4, 8 * 1024, Some(0.0));
    let over = Idle::new(
        OVER_THE_PROCESSOR_BOUND,
        UNDER_THE_MEMORY_BOUND_KIB,
        None,
        &reference,
    );
    assert!(
        over.verdict()
            .iter()
            .all(|line| !line.starts_with("  condition missing ")),
        "no condition is missing on this host"
    );
    assert!(
        over.check()
            .is_err_and(|failure| failure.contains("processor use")),
        "the figure over the bound fails: {:?}",
        over.check()
    );

    let under = Idle::new(0.0075, UNDER_THE_MEMORY_BOUND_KIB, None, &reference);
    assert_eq!(under.check(), Ok(()), "a figure under the bound passes");
}

/// The idle memory bound is a size, so it is asserted on every host.
#[test]
fn a_host_short_of_the_reference_host_still_fails_idle_memory_over_the_bound() {
    let short = record::Conditions::supplied(3, 7 * 1024, None);
    let idle = Idle::new(0.0075, RESIDENT_BOUND_KIB, None, &short);
    assert!(
        idle.check()
            .is_err_and(|failure| failure.contains("resident memory")),
        "resident memory at the bound fails on a short host too: {:?}",
        idle.check()
    );
}

/// KR-PERF-003: where the memory the group holds is not read (macOS), a sum over the bound fails with
/// the words that say the figure is the sum, which counts a shared page once for each process, and
/// that Linux holds the bound to the figure that counts each page once; the record's verdict says the
/// figure is not shown on this host and uses none of the words that `scripts/bench-all.sh` counts as
/// a missed target.
#[test]
fn a_sum_over_the_bound_where_the_group_is_not_read_says_it_is_the_sum_and_shows_no_missed_target()
{
    let counted_as_missed = [
        "not met",
        "below the target",
        "outside the target",
        "not valid",
    ];
    for reference in [
        record::Conditions::supplied(4, 8 * 1024, Some(0.0)),
        record::Conditions::supplied(3, 7 * 1024, None),
    ] {
        let over = Idle::new(0.0075, RESIDENT_BOUND_KIB + 1, None, &reference);

        let failure = over.check().expect_err("a sum over the bound");
        assert!(
            failure.contains("sum of the resident sizes")
                && failure.contains("once for each process")
                && failure.contains("Linux holds the bound"),
            "the failure says what the figure is: {failure}"
        );
        // The script reads the lines that begin with the word verdict.
        let verdict = over
            .verdict()
            .iter()
            .filter(|line| line.starts_with("  verdict "))
            .cloned()
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            verdict.contains("not shown on this host"),
            "the verdict says the figure is not shown here: {verdict}"
        );
        for words in counted_as_missed {
            assert!(
                !verdict.contains(words),
                "and does not read as a missed target (`{words}`): {verdict}"
            );
        }
    }

    // A processor figure over its bound on a host that meets the reference conditions is a miss,
    // whatever the memory says.
    let reference = record::Conditions::supplied(4, 8 * 1024, Some(0.0));
    let missed = Idle::new(
        OVER_THE_PROCESSOR_BOUND,
        RESIDENT_BOUND_KIB + 1,
        None,
        &reference,
    );
    assert!(
        missed
            .verdict()
            .join("\n")
            .contains("the target is not met on this host")
    );
}

/// KR-PERF-003: where the memory the group holds is read, the bound is held to it, and not to the
/// sum of the resident sizes, which counts the program the twenty workers map twenty times.
#[test]
fn memory_is_held_to_what_the_group_holds_where_that_is_read() {
    let reference = record::Conditions::supplied(4, 8 * 1024, Some(0.0));
    // A sum over the bound, beside about 151,000 KiB held.
    let held = Idle::new(0.0075, 515_432, Some(151_496), &reference);
    assert_eq!(
        held.check(),
        Ok(()),
        "a sum over the bound is no failure while the group holds far less"
    );
    assert!(
        held.verdict()
            .iter()
            .any(|line| line.contains("the target is met on this host")),
        "and the verdict reads the held figure: {:?}",
        held.verdict()
    );

    let at_the_bound = Idle::new(0.0075, 515_432, Some(RESIDENT_BOUND_KIB), &reference);
    assert!(
        at_the_bound
            .check()
            .is_err_and(|failure| failure.contains("each resident page counted once")),
        "what the group holds, at the bound, fails: {:?}",
        at_the_bound.check()
    );
}

/// KR-PERF-003: the asserted figure includes what the reader's agreement rule lets a scan miss, so a
/// group whose scan is 8 KiB short of the kernel's resident size and whose pages found are 4 KiB under
/// the bound fails it, and the same group whose scan missed nothing passes.
#[cfg(target_os = "linux")]
#[test]
fn memory_held_includes_what_the_scan_was_accepted_short_by() {
    let reference = record::Conditions::supplied(4, 8 * 1024, Some(0.0));
    let reading = |shortfall_kib: u64| memory::Reading {
        processes: 1,
        resident_kib: RESIDENT_BOUND_KIB - 4,
        own_kib: RESIDENT_BOUND_KIB - 4,
        files_kib: 0,
        combined_kib: RESIDENT_BOUND_KIB - 4,
        swapped_kib: 0,
        beyond_kib: 0,
        shortfall_kib,
        classes: Vec::new(),
        files: Vec::new(),
    };
    let idle = |shortfall_kib: u64| {
        Idle::new(
            0.0075,
            400_000,
            Some(reading(shortfall_kib).held_kib()),
            &reference,
        )
    };

    assert_eq!(
        idle(0).check(),
        Ok(()),
        "4 KiB under the bound, nothing missed"
    );
    assert!(
        idle(8)
            .check()
            .is_err_and(|failure| failure.contains("idle resident memory")),
        "4 KiB under the bound with 8 KiB the scan may have missed fails: {:?}",
        idle(8).check()
    );
}

/// KR-PERF-003, in the specification's table of section 27: "combined controller and 20 idle workers
/// below 500 MiB RSS including allocated grids, caches and idle shared services but excluding the
/// disk spool and the separately reported model". The figure is held here by name only; this holds
/// the name to the requirement's number, so that the bound cannot move without a failing case.
#[test]
fn the_memory_bound_is_the_500_mib_of_the_requirement() {
    assert_eq!(
        RESIDENT_BOUND_KIB, 512_000,
        "KR-PERF-003 names 500 MiB, which is 512,000 KiB"
    );
}

/// What the session workers hold is watched, not held to the requirement: a rise of it above its
/// recorded level by more than the step stops the measurement with the words that a ruling is needed.
#[test]
fn a_workers_held_figure_past_its_recorded_level_fails_asking_for_a_ruling() {
    let reference = record::Conditions::supplied(4, 8 * 1024, Some(0.0));
    let watched = |workers_held_kib: u64| {
        Idle::new(0.0075, 524_000, Some(173_000), &reference).watching(Growth {
            workers_held_kib,
            worker_size_kib: WORKER_SIZE_RECORDED_KIB,
        })
    };
    let at_the_step = watched(WORKERS_HELD_RECORDED_KIB + WORKERS_HELD_ALARM_STEP_KIB);
    assert_eq!(at_the_step.check(), Ok(()), "the step itself is allowed");
    assert!(
        at_the_step
            .verdict()
            .iter()
            .all(|line| !line.starts_with("  alarm ")),
        "and the record has no alarm line: {:?}",
        at_the_step.verdict()
    );

    let past = watched(WORKERS_HELD_RECORDED_KIB + WORKERS_HELD_ALARM_STEP_KIB + 1);
    let failure = past.check().expect_err("a held figure past its alarm");
    assert!(
        failure.contains("session workers hold")
            && failure.contains("a ruling is needed")
            && failure.contains("not the requirement")
            && failure.contains("`by class`")
            && failure.contains("`worker size`"),
        "the alarm says what it is and where to look: {failure}"
    );
    assert!(
        past.verdict()
            .iter()
            .any(|line| line.starts_with("  alarm ") && line.contains("a ruling is needed")),
        "and the record says that it fired: {:?}",
        past.verdict()
    );

    // A low reading, which the kernel's reclaim of mapped pages gives (the session workers held
    // 109,624 KiB at the lowest reading, where they held 110,816 to 112,100 KiB at the normal ones),
    // is no alarm: the figure is watched for a rise only.
    assert_eq!(
        watched(109_624).check(),
        Ok(()),
        "a low reading does not fail"
    );
}

/// The worker program's size on disk is watched the same way: a rise past its recorded level by more
/// than the step fails the measurement with the words that a ruling is needed, and a smaller
/// program does not.
#[test]
fn a_worker_program_past_its_recorded_size_fails_asking_for_a_ruling() {
    let reference = record::Conditions::supplied(4, 8 * 1024, Some(0.0));
    let watched = |worker_size_kib: u64| {
        Idle::new(0.0075, 524_000, Some(173_000), &reference).watching(Growth {
            workers_held_kib: WORKERS_HELD_RECORDED_KIB,
            worker_size_kib,
        })
    };
    let at_the_step = watched(WORKER_SIZE_RECORDED_KIB + WORKER_SIZE_ALARM_STEP_KIB);
    assert_eq!(at_the_step.check(), Ok(()), "the step itself is allowed");
    assert!(
        at_the_step
            .verdict()
            .iter()
            .all(|line| !line.starts_with("  alarm ")),
        "and the record has no alarm line: {:?}",
        at_the_step.verdict()
    );

    let past = watched(WORKER_SIZE_RECORDED_KIB + WORKER_SIZE_ALARM_STEP_KIB + 1);
    let failure = past.check().expect_err("a size past its alarm");
    assert!(
        failure.contains("worker program")
            && failure.contains("a ruling is needed")
            && failure.contains("not the requirement")
            && failure.contains("`by class`")
            && failure.contains("`worker size`"),
        "the alarm says what it is and where to look: {failure}"
    );
    assert!(
        past.verdict()
            .iter()
            .any(|line| line.starts_with("  alarm ") && line.contains("a ruling is needed")),
        "and the record says that it fired: {:?}",
        past.verdict()
    );

    assert_eq!(
        watched(WORKER_SIZE_RECORDED_KIB - 1_000).check(),
        Ok(()),
        "a smaller program does not fail"
    );

    // Both alarms fire together and say so in one failure.
    let both = Idle::new(0.0075, 524_000, Some(173_000), &reference).watching(Growth {
        workers_held_kib: WORKERS_HELD_RECORDED_KIB + WORKERS_HELD_ALARM_STEP_KIB + 1,
        worker_size_kib: WORKER_SIZE_RECORDED_KIB + WORKER_SIZE_ALARM_STEP_KIB + 1,
    });
    let failure = both.check().expect_err("both alarms fired");
    assert!(
        failure.contains("session workers hold") && failure.contains("worker program"),
        "one failure names both: {failure}"
    );
}

/// KR-PERF-003: idle local terminal resources, the daemon and twenty idle sessions' workers and root
/// shells together: processor use averaged over five minutes, and resident memory read once at the
/// end of that window.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "runs for five minutes by design; scripts/performance.sh runs it"]
async fn idle_resources_for_twenty_sessions_and_thirty_two_views() {
    let host = host().await;
    // Every session this measurement creates is recorded here as it is created, and every one of
    // them is closed below whatever the measurement itself did. A measurement that ended by
    // panicking would otherwise leave a worker running for each session it had made.
    let mut owned = Owned::default();
    let measured = idle(&host, &mut owned).await;
    let closed = close_all(&host, &owned).await;

    let measured = measured.unwrap_or_else(|failure| panic!("the measurement: {failure}"));
    closed.unwrap_or_else(|failure| panic!("the sessions this measurement created: {failure}"));
    measured
        .check()
        .unwrap_or_else(|failure| panic!("{failure}"));
    let _ = host.controller;
    let _ = host.worker;
}

/// The test the idle measurement starts a copy of this program to run as the memory reader.
#[cfg(target_os = "linux")]
const MEMORY_READER_TEST: &str =
    "the_idle_measurement_reads_what_its_group_holds_from_a_child_of_this_program";

/// What the group holds with each resident page counted once, as the figure and the lines that say
/// it, read from outside the group by a copy of this program: the controller is the process being
/// read, so a reader inside it would put its own pages into the figure.
///
/// A reading that cannot be taken is an error, which fails the measurement with its reason.
#[cfg(target_os = "linux")]
async fn held_memory(
    workers: &[u32],
    shells: &[u32],
    daemon: u32,
    sum: u64,
) -> Result<(Option<u64>, Option<u64>, Vec<String>), String> {
    let hosts: Vec<u32> = workers
        .iter()
        .copied()
        .filter(|pid| !shells.contains(pid))
        .collect();
    let program = hosts.first().and_then(|&pid| memory::program_of(pid));
    let count = hosts.len();
    let classes = vec![
        memory::Class {
            name: "daemon".to_owned(),
            pids: vec![daemon],
        },
        memory::Class {
            name: "session_workers".to_owned(),
            pids: hosts,
        },
        memory::Class {
            name: "root_shells".to_owned(),
            pids: shells.to_vec(),
        },
    ];
    let reading =
        tokio::task::spawn_blocking(move || memory::read_in_child(MEMORY_READER_TEST, &classes))
            .await
            .map_err(|error| format!("the memory reading's thread: {error}"))?
            .map_err(|reason| format!("the memory the group holds could not be read: {reason}"))?;
    let class = |name: &str| {
        reading.class(name).map_or((0, 0, 0), |class| {
            (class.combined_kib, class.resident_kib, class.swapped_kib)
        })
    };
    let mut lines = vec![
        format!(
            "  resident set      {} KiB with each resident page counted once for the group, each \
             page in swap counted for each process that shows it, and what the scan may have \
             missed, against {RESIDENT_BOUND_KIB} KiB: the asserted figure ({} KiB in memory, of \
             which {} KiB is counted for each process that holds it and {} KiB is file pages \
             counted once; {} KiB in swap; {} KiB the scan was accepted short of the kernel's \
             resident sizes by)",
            reading.held_kib(),
            reading.combined_kib,
            reading.own_kib,
            reading.files_kib,
            reading.swapped_kib,
            reading.shortfall_kib
        ),
        format!(
            "  by class          held, then the resident pages the scan counted for each process: the \
             daemon {} of {} KiB, {count} session workers {} of {} KiB, {} root shells {} of {} KiB \
             (each class's own figures; a file page that two classes map counts once in each, so \
             the first figures do not add up to the whole)",
            class("daemon").0,
            class("daemon").1,
            class("session_workers").0,
            class("session_workers").1,
            shells.len(),
            class("root_shells").0,
            class("root_shells").1
        ),
        format!(
            "  scan              present {} KiB counted for each process (daemon {}, session \
             workers {}, root shells {}) against the process table's {sum} KiB, {} KiB of it \
             beyond the kernel's own resident sizes (zero pages and huge pages, which a resident \
             size leaves out); in swap {} KiB (daemon {}, session workers {}, root shells {})",
            reading.resident_kib,
            class("daemon").1,
            class("session_workers").1,
            class("root_shells").1,
            reading.beyond_kib,
            reading.swapped_kib,
            class("daemon").2,
            class("session_workers").2,
            class("root_shells").2
        ),
    ];
    let program_line = program
        .as_deref()
        .and_then(|path| reading.file(path))
        .map(|file| {
            format!(
                "  worker program    {} KiB resident in each of {count} workers ({} KiB of the sum \
                 above), {} KiB once for the group: {}",
                file.each_kib / count.max(1) as u64,
                file.each_kib,
                file.once_kib,
                file.path
            )
        })
        .unwrap_or_else(|| {
            "  worker program    not named in the reading: its path or its pages are not in it"
                .to_owned()
        });
    lines.push(program_line);
    lines.push(format!(
        "  largest files     {} (file pages resident in the group, counted once)",
        reading
            .files
            .iter()
            .take(4)
            .map(|file| format!("{} {} KiB", file.path, file.once_kib))
            .collect::<Vec<_>>()
            .join(", ")
    ));
    let workers_held = class("session_workers").0;
    Ok((Some(reading.held_kib()), Some(workers_held), lines))
}

/// Where the memory the group holds cannot be read, the memory bound is held to the sum.
#[cfg(not(target_os = "linux"))]
#[allow(
    clippy::unused_async,
    reason = "the reader on Linux is asynchronous and this is its counterpart elsewhere"
)]
async fn held_memory(
    _workers: &[u32],
    _shells: &[u32],
    _daemon: u32,
    _sum: u64,
) -> Result<(Option<u64>, Option<u64>, Vec<String>), String> {
    Ok((
        None,
        None,
        vec![
            "  resident set      not read on this host: no reader of what the group holds, with each \
             resident page counted once, exists here without a privileged port, so the bound is \
             held to the sum above, which is never below it. The requirement's figure is the Linux \
             reading"
                .to_owned(),
        ],
    ))
}

/// The idle measurement reads what its group holds from a copy of this program. This starts such a
/// reader on two copies of the program that hold memory, and the reading counts the program the two
/// of them map once. The group is two other processes and not this one, because this process runs
/// other cases on other threads while the reader is scanning it, which change its mappings, and a
/// scan whose mappings change is read again and then refused.
#[cfg(target_os = "linux")]
#[test]
fn the_idle_measurement_reads_what_its_group_holds_from_a_child_of_this_program() {
    if memory::serve_if_asked() || memory::hold_if_asked() {
        return;
    }
    let first = memory::Holder::spawn(MEMORY_READER_TEST, 4, memory::Hold::Written)
        .expect("a copy of this program that holds memory starts");
    let second = memory::Holder::spawn(MEMORY_READER_TEST, 4, memory::Hold::Written)
        .expect("a second copy of this program that holds memory starts");
    let classes = vec![
        memory::Class {
            name: "daemon".to_owned(),
            pids: vec![first.pid()],
        },
        memory::Class {
            name: "session_workers".to_owned(),
            pids: vec![second.pid()],
        },
    ];

    let reading = memory::read_in_child(MEMORY_READER_TEST, &classes)
        .expect("the group is read from outside");

    assert_eq!(reading.processes, 2);
    assert!(
        reading.own_kib >= 2 * 4 * 1024,
        "what the holders wrote is counted: {} KiB",
        reading.own_kib
    );
    assert!(
        reading.combined_kib < reading.resident_kib,
        "the program both processes map is counted once: {} KiB held, {} KiB counted for each",
        reading.combined_kib,
        reading.resident_kib
    );
    let program = memory::program_of(first.pid()).expect("the holder's program");
    assert!(
        reading
            .file(&program)
            .is_some_and(|file| file.each_kib > file.once_kib),
        "the program is named with its pages once and for each process: {:?}",
        reading.file(&program)
    );
}

/// Takes the idle measurement, reporting a failure rather than ending the process on one.
async fn idle(host: &Host, owned: &mut Owned) -> Result<Idle, String> {
    for _ in 0..IDLE_SESSIONS {
        create(host, owned).await?;
    }
    if owned.sessions.len() != IDLE_SESSIONS {
        return Err(format!("{IDLE_SESSIONS} sessions were created"));
    }

    // Thirty-two views, spread over the sessions, each subscribed to output.
    let mut views = Vec::new();
    for index in 0..ATTACHED_VIEWS {
        let created = &owned.sessions[index % owned.sessions.len()];
        let endpoint = kr_ipc::paths::Endpoint::from_path(
            created
                .endpoint
                .as_ref()
                .ok_or_else(|| "a live session has an endpoint".to_owned())?,
        )
        .map_err(|error| format!("a session's endpoint: {error}"))?;
        views.push(observer(&endpoint, host.environment_id, created.session.session_id).await?);
    }

    // Every process this host is paying for: each session's root shell, and the worker that owns
    // it. The worker is where the canonical grid and the retained output live, so a measurement
    // that counted only the shell would leave out the thing it is meant to be measuring.
    let mut measured: Vec<u32> = Vec::new();
    // Which of them is which, so a figure that misses its bound says whether the cost is in the
    // hosts or in the shells they are holding.
    let mut shells: Vec<u32> = Vec::new();
    for created in &owned.sessions {
        // A session with no root process, or a worker the kernel will not name, is a measurement
        // this host cannot take. Quietly leaving it out would make the answer smaller than the
        // truth, which is the one direction a resource measurement must never be wrong in.
        let root = created
            .session
            .root_process
            .as_ref()
            .ok_or_else(|| "every live session names its root process".to_owned())?;
        let shell = u32::try_from(root.pid.get()).map_err(|_| "a process identifier".to_owned())?;
        measured.push(shell);
        shells.push(shell);
        measured.push(
            parent_of(shell)
                .ok_or_else(|| "the kernel names each root shell's worker".to_owned())?,
        );
    }
    measured.sort_unstable();
    measured.dedup();
    let workers = measured;
    // The daemon is this test process.
    let daemon = std::process::id();

    // The host is read at the two edges of the processor window itself, which is the interval the
    // figure is an average over.
    let window = record::Window::open();
    let started = Instant::now();
    let before = each(&workers, daemon, processor_seconds)?;
    tokio::time::sleep(IDLE_WINDOW).await;
    let after = each(&workers, daemon, processor_seconds)?;
    let elapsed = started.elapsed().as_secs_f64();
    let conditions = window.close();
    // Per process, because a total that missed its bound does not say what spent the time. A
    // reading that went backwards is an identifier that is no longer the process it was, and a
    // pair of readings that do not line up is not a difference: both are refused rather than
    // subtracted into a smaller answer.
    let mut spent: Vec<(u32, f64)> = Vec::with_capacity(after.len());
    for (&(pid, after), &(same, before)) in after.iter().zip(before.iter()) {
        if pid != same {
            return Err("both readings cover the same processes in the same order".to_owned());
        }
        if after < before {
            return Err(format!("process {pid}'s processor time went backwards"));
        }
        spent.push((pid, after - before));
    }
    let used: f64 = spent.iter().map(|&(_, seconds)| seconds).sum();
    let cores = used / elapsed;
    let kind = |pid: u32| {
        if pid == daemon {
            "the daemon"
        } else if shells.contains(&pid) {
            "a root shell"
        } else {
            "a session host"
        }
    };
    let by_kind = |wanted: &str| -> (usize, f64) {
        let mine = spent.iter().filter(|&&(pid, _)| kind(pid) == wanted);
        (
            mine.clone().count(),
            mine.map(|&(_, seconds)| seconds).sum(),
        )
    };
    let (daemons, in_daemon) = by_kind("the daemon");
    let (hosts, in_hosts) = by_kind("a session host");
    let (roots, in_roots) = by_kind("a root shell");
    let mut largest: Vec<(u32, f64)> = spent.clone();
    largest.sort_by(|left, right| right.1.total_cmp(&left.1));
    // Both are read at the endpoint of the window, the sum first and what the group holds at once
    // after it, so that they are two readings of the same moment.
    let sum = total(&workers, daemon, resident_kib)?;
    let held = held_memory(&workers, &shells, daemon, sum).await;
    // A reading that cannot be taken fails the measurement, after the record has kept the rest of
    // what this run found: the processor figure, the sum and the conditions.
    let (combined, workers_held, mut held_lines, mut refusal) = match held {
        Ok((combined, workers_held, lines)) => (combined, workers_held, lines, None),
        Err(reason) => (
            None,
            None,
            vec![format!("  resident set      not read: {reason}")],
            Some(reason),
        ),
    };
    // The worker program's size is read from the file the daemon starts each worker from, where the
    // session workers' held figure is read, so that the two figures the alarms watch come together.
    let growth = match workers_held {
        Some(workers_held_kib) => match std::fs::metadata(&host.worker) {
            Ok(file) => Some(Growth {
                workers_held_kib,
                worker_size_kib: file.len() / 1024,
            }),
            Err(error) => {
                let reason = format!(
                    "the size of the worker program at {} could not be read: {error}",
                    host.worker.display()
                );
                held_lines.push(format!("  worker file       not read: {reason}"));
                refusal = refusal.or(Some(reason));
                None
            }
        },
        None => None,
    };
    if let Some(growth) = &growth {
        held_lines.push(format!(
            "  worker file       {} KiB on disk, the program the daemon starts each worker from; the \
             `worker size` line that the script prints before this case is read from the workspace \
             build's program, another build of the same sources (227 KiB smaller at commit \
             3ace455c69), so its sections are that build's and not this program's",
            growth.worker_size_kib
        ));
        held_lines.push(format!(
            "  growth watch      the session workers hold {} KiB against a recorded level of \
             {WORKERS_HELD_RECORDED_KIB} KiB, with an alarm {WORKERS_HELD_ALARM_STEP_KIB} KiB above it; \
             the worker program is {} KiB on disk against {WORKER_SIZE_RECORDED_KIB} KiB, with an \
             alarm {WORKER_SIZE_ALARM_STEP_KIB} KiB above it; neither is the requirement, and a low \
             reading is no alarm",
            growth.workers_held_kib, growth.worker_size_kib
        ));
    }

    let grid = kr_protocol::session::INVISIBLE_DEFAULT_DIMENSIONS;
    let mut lines = conditions.lines();
    lines.push(format!(
        "  measurement       {IDLE_SESSIONS} idle sessions and {ATTACHED_VIEWS} attached views, no \
         application running; each session holds an allocated canonical grid of {}x{} with its \
         scrollback cache",
        grid.columns.get(),
        grid.rows.get()
    ));
    lines.push(format!(
        "  processor         {cores:.5} of one core averaged over {elapsed:.0} seconds, against \
         {IDLE_CORE_FRACTION}"
    ));
    lines.push(format!(
        "  processor time    {used:.3} s in all over {elapsed:.1} s: {in_hosts:.3} s across {hosts} \
         session hosts, {in_roots:.3} s across {roots} root shells, and {in_daemon:.3} s in \
         {daemons} daemon, which is this measurement's own process and also holds the \
         {ATTACHED_VIEWS} views' client ends"
    ));
    lines.push(format!(
        "  spent the most    {}",
        largest
            .iter()
            .take(5)
            .map(|&(pid, seconds)| format!("{} {pid} {seconds:.3} s", kind(pid)))
            .collect::<Vec<_>>()
            .join(", ")
    ));
    lines.push(format!(
        "  resident          {sum} KiB across {} processes (each session's worker and its root \
         shell) and the daemon{}",
        workers.len(),
        if cfg!(target_os = "linux") {
            ", the sum of their resident sizes, which counts a page that several of them map for \
             each: recorded on this host, with no alarm, and not the requirement"
                .to_owned()
        } else {
            format!(", against {RESIDENT_BOUND_KIB} KiB")
        }
    ));
    lines.extend(held_lines);
    lines.push(
        "  not measured      the whole product's memory with adapters and a description model \
         active"
            .to_owned(),
    );
    if let Some(reason) = refusal {
        lines.push(
            "  verdict           a reading the measurement needs could not be taken, so it fails \
             with the reason on the `resident set` or `worker file` line"
                .to_owned(),
        );
        record::report(RECORD, "KR-PERF-003 idle local terminal resources", &lines);
        drop(views);
        return Err(reason);
    }
    let mut idle = Idle::new(cores, sum, combined, &conditions);
    if let Some(growth) = growth {
        idle = idle.watching(growth);
    }
    lines.extend(idle.verdict());
    // Before anything is asserted, so a run whose target failed keeps the figure.
    record::report(RECORD, "KR-PERF-003 idle local terminal resources", &lines);
    // The views hold connections to the workers. They go before the sessions are closed.
    drop(views);
    Ok(idle)
}

/// KR-PERF-004: a local attach to a warm worker, from the connection to the first usable screen of
/// a 120x40 session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a measurement rather than a test; scripts/performance.sh runs it"]
async fn attach_to_a_usable_screen() {
    let host = host().await;
    // As above: what was created is closed whatever the measurement did with it.
    let mut owned = Owned::default();
    let measured = attach(&host, &mut owned).await;
    let closed = close_all(&host, &owned).await;

    let measured = measured.unwrap_or_else(|failure| panic!("the measurement: {failure}"));
    closed.unwrap_or_else(|failure| panic!("the sessions this measurement created: {failure}"));
    measured
        .check()
        .unwrap_or_else(|failure| panic!("{failure}"));
    let _ = host.controller;
}

/// What the attach measurement established, and whether its host's disk let the target be asserted.
struct Attached {
    slowest: Duration,
    /// What the disk's durable writes fell short of the reference host by, where they did. An attach
    /// is answered after the worker has made three journal records durable, so its time includes
    /// the disk's time for three writes: on a disk slower than the reference host's the figure is
    /// recorded and the target is not asserted. Any other shortfall leaves the target asserted, as
    /// it always has been.
    slow_disk: Option<String>,
}

impl Attached {
    fn new(slowest: Duration, conditions: &record::Conditions) -> Self {
        Self {
            slowest,
            slow_disk: conditions.slow_disk(),
        }
    }

    /// The lines that say what the slowest attach came to against the target, and what stood in the
    /// way of asserting it where something did. A figure over the bound on a slow disk is said to
    /// be outside the target, so that the run's summary counts it as missed.
    fn verdict(&self) -> Vec<String> {
        let verdict = if self.slowest < ATTACH_BOUND {
            "the target is met on this host"
        } else if self.slow_disk.is_some() {
            "the slowest attach is outside the target, with a condition missing, so it is recorded \
             and not asserted here"
        } else {
            "the target is not met on this host"
        };
        let mut lines = vec![format!("  verdict           {verdict}")];
        if let Some(disk) = &self.slow_disk {
            lines.push(format!("  condition missing {disk}"));
        }
        lines
    }

    /// Holds the slowest attach to the bound, unless the disk was slower than the target allows for.
    fn check(&self) -> Result<(), String> {
        if self.slow_disk.is_none() && self.slowest >= ATTACH_BOUND {
            return Err(format!(
                "the slowest attach reached a usable screen within {ATTACH_BOUND:?}: {:?}",
                self.slowest
            ));
        }
        Ok(())
    }
}

/// An attach waits for the disk to make three journal records durable, so a host whose
/// disk takes longer than a reference host's for a durable write records the figure and names the
/// disk rather than failing on it.
#[test]
fn a_host_with_a_slow_disk_records_the_attach_figure_without_asserting_it() {
    let slow = record::Conditions::supplied(4, 8 * 1024, Some(0.0)).with_durable_writes(2, 170);
    assert!(
        slow.shortfalls()
            .iter()
            .any(|shortfall| shortfall.contains("170.0 ms")),
        "the host's shortfalls name the slow disk, so a measurement that asserts only without shortfalls does not assert here: {:?}",
        slow.shortfalls()
    );
    let attached = Attached::new(Duration::from_millis(520), &slow);
    assert!(
        attached
            .slow_disk
            .as_deref()
            .is_some_and(|disk| disk.contains("170.0 ms")),
        "the record names how long the disk took: {:?}",
        attached.slow_disk
    );
    assert_eq!(
        attached.check(),
        Ok(()),
        "a host whose disk is slower than a reference host's is not failed on the attach figure"
    );
    // The run's summary counts a verdict that says the figure is outside the target as a miss.
    let lines = attached.verdict();
    assert!(
        lines[0].contains("outside the target") && lines[0].contains("not asserted"),
        "the figure over the bound is still recorded as outside it: {lines:#?}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("  condition missing ") && line.contains("170.0 ms")),
        "and the disk is named: {lines:#?}"
    );
}

/// Where the disk is as fast as a reference host's, or was not read, the bound is
/// asserted, and so it is on a host short in any other way.
#[test]
fn a_host_with_a_fast_disk_fails_an_attach_over_the_bound() {
    let over = Duration::from_millis(520);
    for conditions in [
        record::Conditions::supplied(4, 8 * 1024, Some(0.0)).with_durable_writes(2, 3),
        record::Conditions::supplied(4, 8 * 1024, Some(0.0)),
        record::Conditions::supplied(3, 7 * 1024, None).with_durable_writes(2, 3),
    ] {
        let attached = Attached::new(over, &conditions);
        assert!(
            attached
                .check()
                .is_err_and(|failure| failure.contains("usable screen")),
            "the figure over the bound fails: {:?}",
            attached.check()
        );
        let lines = attached.verdict();
        assert!(
            lines.len() == 1 && lines[0].contains("is not met on this host"),
            "and is said to be missed, with no condition named: {lines:#?}"
        );
    }
    let under = Attached::new(
        Duration::from_millis(40),
        &record::Conditions::supplied(4, 8 * 1024, Some(0.0)).with_durable_writes(2, 3),
    );
    assert_eq!(under.check(), Ok(()), "a figure under the bound passes");
    let lines = under.verdict();
    assert!(
        lines.len() == 1 && lines[0].contains("is met on this host"),
        "and is said to be met: {lines:#?}"
    );
}

/// Times the attachments and returns the slowest, reporting a failure rather than ending on one.
async fn attach(host: &Host, owned: &mut Owned) -> Result<Attached, String> {
    create(host, owned).await?;
    let created = owned
        .sessions
        .last()
        .ok_or_else(|| "a session".to_owned())?;

    // Both presentations are measured. A terminal of the session's own size is handed the stream
    // directly; one of any other size is drawn a rendering of the canonical grid, and a person
    // waits for the screen either way.
    let window = record::Window::open_with_disk(host.temp.environment().state_root());
    let direct = attach_samples(host, created, Dimensions::new(120, 40)).await;
    let projected = attach_samples(host, created, Dimensions::new(80, 24)).await;
    let conditions = window.close();

    let complete = direct.len() == 5 && projected.len() == 5;
    let slowest = direct.iter().chain(projected.iter()).max().copied();
    let mut lines = conditions.lines();
    lines.push(
        "  measurement       a local attachment to a live session at 120x40, from the connection \
         to the moment a person could look at the screen: the connection, the worker's proof, the \
         attachment, the subscription, and the screen itself arriving, decoding and being made \
         ready to look at. A terminal of the session's own size reaches that when bytes arrive \
         that place the cursor, which is how a restoration ends; a projected one reaches it when \
         the last row page of its snapshot arrives, the client library installs the screen and \
         paints it, because a client holding part of a screen is holding no screen and a screen \
         nobody has drawn is not one anybody can look at. Writing those bytes to a physical \
         terminal, and that terminal's own render, are outside this figure: there is no terminal \
         here."
            .to_owned(),
    );
    lines.push(format!(
        "  direct            {} (a terminal of the session's own size)",
        report(&direct)
    ));
    lines.push(format!(
        "  projected         {} (a terminal of 80x24 onto the same session)",
        report(&projected)
    ));
    lines.push(format!(
        "  slowest           {} against {:.3} ms",
        slowest.map_or_else(
            || "none".to_owned(),
            |slowest| format!("{:.3} ms", slowest.as_secs_f64() * 1000.0)
        ),
        ATTACH_BOUND.as_secs_f64() * 1000.0
    ));
    let attached = slowest.map(|slowest| Attached::new(slowest, &conditions));
    match &attached {
        Some(attached) if complete => lines.extend(attached.verdict()),
        _ => lines.push(
            "  verdict           this measurement is not valid: not every attachment reached a \
             screen, so the target is neither met nor missed here"
                .to_owned(),
        ),
    }
    // Before anything is asserted, so a run whose target failed keeps the figure.
    record::report(
        RECORD,
        "KR-PERF-004 local attach to a usable screen",
        &lines,
    );
    if direct.len() != 5 {
        return Err("every direct attachment reached a screen".to_owned());
    }
    if projected.len() != 5 {
        return Err("every projected attachment reached a screen".to_owned());
    }
    attached.ok_or_else(|| "samples".to_owned())
}

/// Closes every session this measurement created and waits for the daemon to record each closure.
///
/// A measurement that simply exited would leave a worker running for every session it made, for as
/// long as the machine stayed up, because a worker is deliberately not ended by whatever created
/// it. Every session a run creates is therefore closed by that run. What is waited for is the
/// daemon's own record of the closure rather than the worker's entry in the process table, because
/// a process that has exited and has not yet been reaped is still an entry and is not a session.
async fn close_all(host: &Host, owned: &Owned) -> Result<(), String> {
    let endpoint = host
        .temp
        .environment()
        .controller_endpoint()
        .map_err(|error| format!("the daemon's endpoint: {error}"))?;
    // The connection is opened again whenever it fails. A transport failure on one close would
    // otherwise leave every session after it in the list unasked, which is the thing this exists
    // to prevent.
    let mut client = None;
    let mut refused = Vec::new();
    // What the daemon says this environment holds, not only what the measurement kept a note of.
    // A create whose answer never arrived is a session all the same, and this host is the
    // measurement's own, so everything in it is the measurement's to close.
    let mut wanted: std::collections::BTreeSet<_> = owned
        .sessions
        .iter()
        .map(|created| created.session.session_id)
        .collect();
    // Asked until it answers. A list that failed once is not an empty environment, and treating it
    // as one is how a live worker outlives the run that made it.
    let mut listing = Err("the daemon's session list was never asked".to_owned());
    for _ in 0..LIST_ATTEMPTS {
        listing = list_sessions(&endpoint, host.environment_id).await;
        if listing.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    match listing {
        Ok(listed) => wanted.extend(listed),
        Err(error) => refused.push(format!("the daemon's session list: {error}")),
    }
    // A create whose answer was lost is asked about again here, under the identifier it was made
    // with. The daemon answers a repeat with the outcome it recorded, so this names the session
    // that create made; if it made none, this makes one, which is then closed with the rest. Either
    // way nothing this measurement started is left behind, which is what the list alone cannot
    // promise: a worker the daemon momentarily cannot read is absent from it.
    for request in &owned.unresolved {
        let action = request.action_id;
        match ask_create(host, request, CREATE_ATTEMPTS).await {
            Ok(created) => {
                wanted.insert(created.session.session_id);
            }
            // The daemon would not name what this request made. Everything live in this environment
            // is closed below whatever that was, and the run says it could not account for the
            // request rather than ending quietly.
            Err(failure) => {
                refused.push(format!("{action}: what it made was never named: {failure}"));
            }
        }
    }
    if wanted.is_empty() {
        return if refused.is_empty() {
            Ok(())
        } else {
            Err(format!("the daemon answered: {refused:?}"))
        };
    }
    for session_id in &wanted {
        let session_id = *session_id;
        let mut attempts = 0;
        loop {
            attempts += 1;
            let connected = match client.take() {
                Some(client) => client,
                None => {
                    match LocalClient::connect(&endpoint, LocalClientKind::Cli, build()).await {
                        Ok(client) => client,
                        Err(error) => {
                            refused.push(format!("{session_id}: connect: {error}"));
                            break;
                        }
                    }
                }
            };
            let mut connected = connected;
            match connected
                .mutate(
                    Method::SessionClose,
                    ActionId::new(kr_ipc::new_uuid()),
                    ActionTarget {
                        environment_id: host.environment_id,
                        session_id: Nullable::some(session_id),
                        session_epoch: Nullable::some(SessionEpoch::V1),
                        application_instance_id: Nullable::null(),
                        agent_binding_revision: Nullable::null(),
                    },
                    &kr_protocol::session::SessionCloseParams { session_id },
                )
                .await
            {
                Ok(Ok(_)) => {
                    client = Some(connected);
                    break;
                }
                // The daemon answered and refused. The connection is still good, and the answer is
                // reported at the end rather than stopping the rest of the closes.
                Ok(Err(error)) => {
                    client = Some(connected);
                    refused.push(format!("{session_id}: {error}"));
                    break;
                }
                // The connection failed. It is opened again and this session asked once more,
                // because a session that was never asked is a worker that keeps running.
                Err(error) => {
                    if attempts >= 2 {
                        refused.push(format!("{session_id}: {error}"));
                        break;
                    }
                }
            }
        }
    }

    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        let mut connected = match client.take() {
            Some(client) => client,
            None => LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
                .await
                .map_err(|error| format!("connect to the daemon: {error}"))?,
        };
        let listed = connected
            .request(
                Method::SessionList,
                &kr_protocol::session::SessionListParams {
                    environment_id: Nullable::null(),
                    include_closed: true,
                },
            )
            .await
            .map_err(|error| format!("the list call: {error}"))
            .and_then(|answer| answer.map_err(|error| format!("the list failed: {error}")))
            .and_then(|value| {
                value
                    .to_typed::<kr_protocol::session::SessionListResult>()
                    .map_err(|error| format!("the list result: {error}"))
            });
        client = Some(connected);
        let listed = listed?;
        let closed: std::collections::BTreeSet<_> = listed
            .sessions
            .iter()
            .filter(|summary| summary.state == kr_protocol::session::SessionState::Closed)
            .map(|summary| summary.session_id)
            .collect();
        let remaining: Vec<_> = wanted.difference(&closed).copied().collect();
        if remaining.is_empty() {
            break;
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "every session this measurement created finished closing: {remaining:?} did not"
            ));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    if refused.is_empty() {
        Ok(())
    } else {
        Err(format!("the daemon accepted every close: {refused:?}"))
    }
}

/// Returns every session the daemon holds for this environment, closed ones aside.
async fn list_sessions(
    endpoint: &kr_ipc::paths::Endpoint,
    environment_id: EnvironmentId,
) -> Result<Vec<SessionId>, String> {
    let mut client = LocalClient::connect(endpoint, LocalClientKind::Cli, build())
        .await
        .map_err(|error| format!("connect to the daemon: {error}"))?;
    let listed: kr_protocol::session::SessionListResult = client
        .request(
            Method::SessionList,
            &kr_protocol::session::SessionListParams {
                environment_id: Nullable::some(environment_id),
                include_closed: false,
            },
        )
        .await
        .map_err(|error| format!("the list call: {error}"))?
        .map_err(|error| format!("the list failed: {error}"))?
        .to_typed()
        .map_err(|error| format!("the list result: {error}"))?;
    Ok(listed
        .sessions
        .iter()
        .filter(|summary| summary.state != kr_protocol::session::SessionState::Closed)
        .map(|summary| summary.session_id)
        .collect())
}

/// Returns a process's parent, which for a session's root shell is its worker.
fn parent_of(pid: u32) -> Option<u32> {
    let listing = std::process::Command::new("ps")
        .args(["-o", "ppid=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    String::from_utf8_lossy(&listing.stdout)
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|parent| *parent > 1)
}

/// Renders a set of samples for the measurement's own output.
fn report(samples: &[Duration]) -> String {
    samples
        .iter()
        .map(|sample| format!("{:.3} ms", sample.as_secs_f64() * 1000.0))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Times five attachments of one size, from the connection to a screen somebody could look at.
async fn attach_samples(
    host: &Host,
    created: &SessionCreateResult,
    dimensions: Dimensions,
) -> Vec<Duration> {
    let endpoint =
        kr_ipc::paths::Endpoint::from_path(created.endpoint.as_ref().expect("a live session"))
            .expect("an endpoint");
    let mut samples = Vec::new();
    for _ in 0..5 {
        let started = Instant::now();
        // A usable screen is the whole sequence a person waits for: the connection, the worker's
        // proof, the attachment, the subscription, the screen arriving, and the client making it
        // ready to look at. A measurement that stopped at the first byte would be measuring the
        // transport.
        let Ok(mut client) = LocalClient::connect(&endpoint, LocalClientKind::Cli, build()).await
        else {
            // A sample that could not be taken is the absence of one. It is reported that way
            // rather than by panicking, because the caller has sessions to close first.
            return Vec::new();
        };
        let mut requested = CanonicalSet::new();
        requested.insert(AttachmentCapability::ObserveTerminal);
        requested.insert(AttachmentCapability::Input);
        let attached: kr_protocol::attachment::SessionAttachResult = match client
            .mutate(
                Method::SessionAttach,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget {
                    environment_id: host.environment_id,
                    session_id: Nullable::some(created.session.session_id),
                    session_epoch: Nullable::some(SessionEpoch::V1),
                    application_instance_id: Nullable::null(),
                    agent_binding_revision: Nullable::null(),
                },
                &SessionAttachParams {
                    session_id: created.session.session_id,
                    mode: AttachMode::Terminal,
                    claim_geometry: false,
                    dimensions: Nullable::some(dimensions),
                    terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
                    requested,
                },
            )
            .await
        {
            Ok(Ok(value)) => match value.to_typed() {
                Ok(attached) => attached,
                Err(_) => return Vec::new(),
            },
            _ => return Vec::new(),
        };
        let mut streams = CanonicalSet::new();
        streams.insert(EventStream::Output);
        if !matches!(
            client
                .request(
                    Method::EventsSubscribe,
                    &EventsSubscribeParams {
                        session_id: created.session.session_id,
                        attachment_id: attached.attachment.attachment_id,
                        streams,
                        from_cursor: Nullable::null(),
                    },
                )
                .await,
            Ok(Ok(_))
        ) {
            return Vec::new();
        }
        // The screen itself. This is what the person sees, and it is where the clock stops. The
        // two presentations reach it by different routes: a terminal of the session's own size is
        // sent the bytes that put it into the session's state, and a projected client is sent the
        // canonical grid as state and draws it itself. Both are held to the same standard, which
        // is a screen somebody could look at: bytes that place the cursor, or a whole snapshot the
        // client library has installed and painted.
        let mut projection = kr_client::projection::Projection::new();
        let screen = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let Ok(frame) = client.recv().await else {
                    return false;
                };
                let kr_protocol::envelope::ControlFrame::Notification(notification) = frame else {
                    continue;
                };
                if notification.event_type.as_str() == "session.output" {
                    if let Ok(event) = notification
                        .payload
                        .to_typed::<kr_protocol::recovery::OutputEvent>()
                    {
                        // A screen a terminal can draw, not merely a frame that arrived: the
                        // payload decodes and it places the cursor, which every restoration ends
                        // by doing.
                        return ends_a_restoration(event.bytes.as_slice());
                    }
                    continue;
                }
                let Some(event) = kr_client::projection::decode(
                    notification.event_type.as_str(),
                    &notification.payload,
                ) else {
                    continue;
                };
                // Applied as the client applies it, which is the only thing that can say whether
                // the client is holding a screen: a page belonging to another snapshot, or an
                // update against a base it does not hold, leaves it holding nothing.
                let applied = projection.apply(event);
                if matches!(applied, kr_client::projection::Applied::Installed) {
                    let Some(held) = projection.screen() else {
                        return false;
                    };
                    // And drawn. A client holding a screen nobody has drawn is not a screen a
                    // person can look at, and drawing it is the client's own work, so it is inside
                    // the figure rather than outside it.
                    let painted = kr_client::projection::paint::install(
                        held,
                        kr_client::projection::paint::Window::of(held),
                        kr_client::projection::paint::Keyboard::NOTHING,
                    );
                    return !painted.bytes.is_empty();
                }
            }
        })
        .await
        .unwrap_or(false);
        // A sample that never reached a screen is not a sample. It is reported as the absence of
        // one rather than panicking here, because the caller has sessions to close first.
        if !screen {
            return Vec::new();
        }
        samples.push(started.elapsed());
    }
    samples
}

/// Whether a restoration's bytes end the way a restoration ends.
///
/// Not "contains an escape sequence": a frame carrying half a screen also does. And not a cursor
/// address alone, because a restoration addresses the cursor for every row it draws. What only the
/// end has is both: the cursor placed where the session's own cursor is, and the cursor's
/// visibility set after it. Finding the two together is finding a screen a terminal can draw.
fn ends_a_restoration(bytes: &[u8]) -> bool {
    places_the_cursor(bytes) && sets_cursor_visibility(bytes)
}

/// Whether the bytes *end* by setting the cursor's visibility, which is how a restoration ends.
///
/// Not "contains": a restoration sets mode 25 among the modes it installs, before it paints a
/// single row. What only its end has is this sequence with nothing after it.
fn sets_cursor_visibility(bytes: &[u8]) -> bool {
    bytes.ends_with(b"\x1b[?25h") || bytes.ends_with(b"\x1b[?25l")
}

/// Whether the bytes address the cursor.
fn places_the_cursor(bytes: &[u8]) -> bool {
    let mut index = 0;
    while let Some(position) = bytes[index..]
        .windows(2)
        .position(|window| window == b"\x1b[")
    {
        let mut at = index + position + 2;
        while bytes
            .get(at)
            .is_some_and(|byte| byte.is_ascii_digit() || *byte == b';')
        {
            at += 1;
        }
        if matches!(bytes.get(at), Some(b'H') | Some(b'f')) {
            return true;
        }
        index = index + position + 2;
        if index >= bytes.len() {
            break;
        }
    }
    false
}

/// Attaches an observing view and subscribes it to output.
async fn observer(
    endpoint: &kr_ipc::paths::Endpoint,
    environment_id: EnvironmentId,
    session_id: SessionId,
) -> Result<LocalClient, String> {
    let mut client = LocalClient::connect(endpoint, LocalClientKind::Cli, build())
        .await
        .map_err(|error| format!("connect to a worker: {error}"))?;
    let mut requested = CanonicalSet::new();
    requested.insert(AttachmentCapability::ObserveTerminal);
    let attached: kr_protocol::attachment::SessionAttachResult = client
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            ActionTarget {
                environment_id,
                session_id: Nullable::some(session_id),
                session_epoch: Nullable::some(SessionEpoch::V1),
                application_instance_id: Nullable::null(),
                agent_binding_revision: Nullable::null(),
            },
            &SessionAttachParams {
                session_id,
                mode: AttachMode::Terminal,
                claim_geometry: false,
                // The session's own size, with the terminal this client probed declared, so the
                // attachment is served the stream directly. A different size, or no declaration,
                // is served a rendering of the canonical screen instead.
                dimensions: Nullable::some(kr_protocol::session::INVISIBLE_DEFAULT_DIMENSIONS),
                terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
                requested,
            },
        )
        .await
        .map_err(|error| format!("the attach call: {error}"))?
        .map_err(|error| format!("the attach failed: {error}"))?
        .to_typed()
        .map_err(|error| format!("the attach result: {error}"))?;
    let mut streams = CanonicalSet::new();
    streams.insert(EventStream::Output);
    client
        .request(
            Method::EventsSubscribe,
            &EventsSubscribeParams {
                session_id,
                attachment_id: attached.attachment.attachment_id,
                streams,
                from_cursor: Nullable::null(),
            },
        )
        .await
        .map_err(|error| format!("the subscribe call: {error}"))?
        .map_err(|error| format!("the subscription failed: {error}"))?;
    Ok(client)
}

/// The root program of the session the output measurement types into: raw mode, bracketed paste
/// switched on, then a wait for one byte before a background producer starts printing, and an echo
/// of whatever it is sent after that. The echo shows the control bytes it receives as printable
/// text (`^[` for an escape), because the terminal engine holds a bare escape back until a byte
/// follows it, and the producer's next line would be that byte. The producer prints lines of
/// letters and digits that hold neither `x` nor `^`, which are the two bytes the measurement waits
/// for.
#[cfg(unix)]
const ECHOES_UNDER_OUTPUT: &str = "#!/bin/sh\n\
    stty raw -echo\n\
    printf '\\033[?2004hkr-ready.'\n\
    dd bs=1 count=1 > /dev/null 2>&1\n\
    line=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n\
    ( while :; do i=0; while [ $i -lt 500 ]; do printf '%s\\n' \"$line\"; i=$((i+1)); done; sleep 0.01; done ) &\n\
    exec cat -uv\n";

/// How many keystrokes the output measurement sends.
#[cfg(unix)]
const OUTPUT_SAMPLES: usize = 1_000;

/// Input round trips and the echo of every paste-delimiter prefix, beside the input benchmark's
/// figures, through real worker processes: twenty sessions and thirty-two views on a daemon that
/// starts each worker as its own process, the one typed into printing sustained output. The input
/// benchmark builds its workers inside its own process, so it cannot show what the shipped worker
/// executable does; this runs the executable itself. The figures are recorded, and the measurement
/// asserts only that every exchange completed as it should: a keystroke forwarded whole, a prefix
/// held, an echo seen. It asserts no latency or deadline bound.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a measurement rather than a test; run by hand with the worker program under test"]
async fn input_through_real_workers_while_a_session_prints() {
    let host = host().await;
    let mut owned = Owned::default();
    let measured = input_under_output(&host, &mut owned).await;
    let closed = close_all(&host, &owned).await;
    measured.unwrap_or_else(|failure| panic!("the measurement: {failure}"));
    closed.unwrap_or_else(|failure| panic!("the sessions this measurement created: {failure}"));
    let _ = host.controller;
    let _ = host.worker;
}

#[cfg(unix)]
async fn input_under_output(host: &Host, owned: &mut Owned) -> Result<(), String> {
    use kr_protocol::input::{
        InputAcquireParams, InputAcquireResult, InputContent, InputWriteParams,
    };

    // Nineteen idle sessions and thirty-two views, beside the session that is typed into. Section 27
    // states twenty live shells and thirty-two views for an idle host; typing into one of them while
    // it prints is this measurement's choice.
    for _ in 1..IDLE_SESSIONS {
        create(host, owned).await?;
    }
    let program = host.temp.root().join("echoes-under-output.sh");
    kr_ipc::testing::place_script(&program, ECHOES_UNDER_OUTPUT);
    let params = SessionCreateParams {
        shell: Nullable::some(program.display().to_string()),
        ..create_params(host)
    };
    let (mut creator, request) = compose_params(host, &params).await?;
    let typed = admit(host, owned, &mut creator, request).await?;
    let mut views = Vec::new();
    for index in 0..ATTACHED_VIEWS {
        let created = &owned.sessions[index % (owned.sessions.len() - 1)];
        let endpoint = kr_ipc::paths::Endpoint::from_path(
            created
                .endpoint
                .as_ref()
                .ok_or_else(|| "a live session has an endpoint".to_owned())?,
        )
        .map_err(|error| format!("a session's endpoint: {error}"))?;
        views.push(observer(&endpoint, host.environment_id, created.session.session_id).await?);
    }

    let session_id = typed.session.session_id;
    let endpoint = kr_ipc::paths::Endpoint::from_path(
        typed
            .endpoint
            .as_ref()
            .ok_or_else(|| "a live session has an endpoint".to_owned())?,
    )
    .map_err(|error| format!("the session's endpoint: {error}"))?;
    let target = ActionTarget {
        environment_id: host.environment_id,
        session_id: Nullable::some(session_id),
        session_epoch: Nullable::some(SessionEpoch::V1),
        application_instance_id: Nullable::null(),
        agent_binding_revision: Nullable::null(),
    };
    let mut client = LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
        .await
        .map_err(|error| format!("connect to the worker: {error}"))?;
    let mut requested = CanonicalSet::new();
    requested.insert(AttachmentCapability::ObserveTerminal);
    requested.insert(AttachmentCapability::Input);
    let attached: kr_protocol::attachment::SessionAttachResult = client
        .mutate(
            Method::SessionAttach,
            ActionId::new(kr_ipc::new_uuid()),
            target.clone(),
            &SessionAttachParams {
                session_id,
                mode: AttachMode::Terminal,
                claim_geometry: false,
                dimensions: Nullable::some(kr_protocol::session::INVISIBLE_DEFAULT_DIMENSIONS),
                terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
                requested,
            },
        )
        .await
        .map_err(|error| format!("the attach call: {error}"))?
        .map_err(|error| format!("the attach failed: {error}"))?
        .to_typed()
        .map_err(|error| format!("the attach result: {error}"))?;
    let attachment_id = attached.attachment.attachment_id;
    let mut streams = CanonicalSet::new();
    streams.insert(EventStream::Output);
    client
        .request(
            Method::EventsSubscribe,
            &EventsSubscribeParams {
                session_id,
                attachment_id,
                streams,
                from_cursor: Nullable::null(),
            },
        )
        .await
        .map_err(|error| format!("the subscribe call: {error}"))?
        .map_err(|error| format!("the subscription failed: {error}"))?;
    let lease: InputAcquireResult = client
        .mutate(
            Method::InputAcquire,
            ActionId::new(kr_ipc::new_uuid()),
            target,
            &InputAcquireParams {
                session_id,
                attachment_id,
                expected_epoch: Nullable::null(),
            },
        )
        .await
        .map_err(|error| format!("the acquire call: {error}"))?
        .map_err(|error| format!("the acquire failed: {error}"))?
        .to_typed()
        .map_err(|error| format!("the acquire result: {error}"))?;
    let epoch = lease.lease.epoch;

    // The root program is waiting for a byte once it has printed its first words, and the screen
    // this attachment was given holds them because nothing else has been printed. Then one byte
    // starts its producer, and the first line the producer prints says the session is printing.
    let mut seen = Vec::new();
    wait_for_output(&mut client, &mut seen, b"kr-ready.").await?;
    let mut sequence = 0_u64;
    tokio::time::timeout(
        Duration::from_secs(10),
        client.request(
            Method::InputWrite,
            &InputWriteParams {
                session_id,
                attachment_id,
                epoch,
                sequence: kr_protocol::ids::InputSequence::new(sequence),
                input: InputContent::Bytes {
                    bytes: kr_protocol::scalars::Bytes::new(b"s".to_vec()),
                },
            },
        ),
    )
    .await
    .map_err(|_| "the start byte was not answered within ten seconds".to_owned())?
    .map_err(|error| format!("the start byte did not reach the worker: {error}"))?
    .map_err(|error| format!("the start byte was refused: {}", error.message))?;
    sequence += 1;
    wait_for_output(&mut client, &mut seen, b"0123456789abcdef").await?;

    let window = record::Window::open();
    let measured_from = Instant::now();
    let mut printed = 0_u64;
    // One byte at a time, each waited for in the session's output: the byte `x` is in no line the
    // producer prints, so the first output that holds one is this keystroke's echo.
    let mut samples = Vec::with_capacity(OUTPUT_SAMPLES);
    for _ in 0..OUTPUT_SAMPLES {
        let (answer, echoed) = send_and_wait(
            &mut client,
            &InputWriteParams {
                session_id,
                attachment_id,
                epoch,
                sequence: kr_protocol::ids::InputSequence::new(sequence),
                input: InputContent::Bytes {
                    bytes: kr_protocol::scalars::Bytes::new(b"x".to_vec()),
                },
            },
            sequence + 1,
            b'x',
            &mut printed,
        )
        .await?;
        sequence += 1;
        if answer.forwarded_bytes.get() != 1 {
            return Err("a single ordinary byte was forwarded whole".to_owned());
        }
        samples.push(echoed);
    }
    samples.sort_unstable();

    // Every proper prefix of both paste delimiters, each alone. The root program echoes an escape as
    // `^[`, so the byte that is waited for is `^`, which the producer never prints.
    let mut holds = Vec::new();
    for (name, delimiter) in [("start", &b"\x1b[200~"[..]), ("end", &b"\x1b[201~"[..])] {
        for length in 1..delimiter.len() {
            let (answer, held) = send_and_wait(
                &mut client,
                &InputWriteParams {
                    session_id,
                    attachment_id,
                    epoch,
                    sequence: kr_protocol::ids::InputSequence::new(sequence),
                    input: InputContent::Bytes {
                        bytes: kr_protocol::scalars::Bytes::new(delimiter[..length].to_vec()),
                    },
                },
                sequence + 1,
                b'^',
                &mut printed,
            )
            .await?;
            sequence += 1;
            if answer.held_prefix_bytes.get() != length as u64 {
                return Err(format!(
                    "a prefix of {length} byte{} of the {name} delimiter was not held: {} held",
                    if length == 1 { "" } else { "s" },
                    answer.held_prefix_bytes.get()
                ));
            }
            holds.push((
                format!(
                    "{name} delimiter, {length} byte{}",
                    if length == 1 { "" } else { "s" }
                ),
                held,
            ));
        }
    }
    let printing = printed as f64 / measured_from.elapsed().as_secs_f64() / (1024.0 * 1024.0);
    let conditions = window.close();
    drop(client);
    drop(views);

    let milliseconds = |duration: Duration| format!("{:.3} ms", duration.as_secs_f64() * 1000.0);
    let rank = |fraction: f64| {
        let index = ((samples.len() as f64 * fraction).ceil() as usize).clamp(1, samples.len());
        samples[index - 1]
    };
    let mut lines = conditions.lines();
    lines.push(format!(
        "  measurement       {OUTPUT_SAMPLES} single-byte writes and every proper prefix of both \
         paste delimiters, typed into one session of a daemon that starts each worker as its own \
         process, beside {} idle sessions and {ATTACHED_VIEWS} attached views; the typed session \
         prints throughout, and each figure runs from the write to the output holding the byte its \
         root program echoes, read by the typing client",
        IDLE_SESSIONS - 1
    ));
    lines.push(format!(
        "  output            {printing:.2} MiB a second reached the typing client over the \
         measurement"
    ));
    lines.push(format!(
        "  samples           {}: median {}, p95 {}, p99 {}, worst {}",
        samples.len(),
        milliseconds(rank(0.5)),
        milliseconds(rank(0.95)),
        milliseconds(rank(0.99)),
        milliseconds(samples[samples.len() - 1])
    ));
    for (what, held) in &holds {
        lines.push(format!(
            "  echoed after      {}: {what}",
            milliseconds(*held)
        ));
    }
    lines.push(format!(
        "  echoed longest    {}, after the write of a prefix whose recogniser deadline is {}",
        milliseconds(
            holds
                .iter()
                .map(|(_, held)| *held)
                .max()
                .unwrap_or_default()
        ),
        milliseconds(kr_worker::input::RECOGNISER_DEADLINE)
    ));
    record::report(
        RECORD,
        "Input round trips and prefix echoes through real workers under sustained output, beside \
         KR-PERF-001 and KR-PERF-002",
        &lines,
    );
    Ok(())
}

/// The bytes of one output event, or nothing for any other frame.
#[cfg(unix)]
fn output_bytes(frame: &kr_protocol::envelope::ControlFrame) -> Result<Vec<u8>, String> {
    use kr_protocol::envelope::ControlFrame;
    match frame {
        ControlFrame::Notification(notification)
            if notification.event_type.as_str() == "session.output" =>
        {
            let event = notification
                .payload
                .to_typed::<kr_protocol::recovery::OutputEvent>()
                .map_err(|error| format!("the output did not decode: {error}"))?;
            Ok(event.bytes.as_slice().to_vec())
        }
        _ => Ok(Vec::new()),
    }
}

/// Reads output until it holds `needle`, for at most a minute. `seen` carries the end of what was
/// read, so a needle split across two events is still found.
#[cfg(unix)]
async fn wait_for_output(
    client: &mut LocalClient,
    seen: &mut Vec<u8>,
    needle: &[u8],
) -> Result<(), String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
    loop {
        if seen.windows(needle.len()).any(|window| window == needle) {
            return Ok(());
        }
        // Checked here as well as by the timeout below: a read that is ready is polled before the
        // timer, so output that never pauses could otherwise hold the wait past its end.
        if tokio::time::Instant::now() >= deadline {
            return Err(format!(
                "the root program printed nothing like {:?} in a minute",
                String::from_utf8_lossy(needle)
            ));
        }
        if seen.len() >= needle.len() {
            seen.drain(..seen.len() - (needle.len() - 1));
        }
        let frame = tokio::time::timeout_at(deadline, client.recv())
            .await
            .map_err(|_| {
                format!(
                    "the root program printed nothing like {:?} in a minute",
                    String::from_utf8_lossy(needle)
                )
            })?
            .map_err(|error| format!("the connection ended: {error}"))?;
        seen.extend(output_bytes(&frame)?);
    }
}

/// Writes input and returns the worker's answer and how long the first output holding `wanted`
/// took to reach this client, adding the size of the output the client received to `printed`. The
/// answer and the output arrive on one connection in either order, and the write, the answer and the
/// echo together have ten seconds, however much unrelated output arrives in them.
#[cfg(unix)]
async fn send_and_wait(
    client: &mut LocalClient,
    params: &kr_protocol::input::InputWriteParams,
    request: u64,
    wanted: u8,
    printed: &mut u64,
) -> Result<(kr_protocol::input::InputWriteResult, Duration), String> {
    use kr_protocol::envelope::{ControlFrame, Outcome, ParamsValue, Request};
    let request_id = kr_protocol::ids::RequestId::new(request);
    let encoded = ParamsValue::from_typed(params)
        .map_err(|error| format!("the request did not encode: {error}"))?;
    let started = Instant::now();
    let deadline = tokio::time::Instant::from_std(started + Duration::from_secs(10));
    tokio::time::timeout_at(
        deadline,
        client.send(&ControlFrame::Request(Request {
            request_id,
            method: Method::InputWrite.into(),
            method_version: kr_protocol::method::MethodVersion::V1,
            params: encoded,
        })),
    )
    .await
    .map_err(|_| "the write did not reach the worker within ten seconds".to_owned())?
    .map_err(|error| format!("the write did not reach the worker: {error}"))?;
    let mut answer = None;
    let mut echoed = None;
    while answer.is_none() || echoed.is_none() {
        // Checked here as well as by the timeout below, for the reason given in `wait_for_output`.
        if tokio::time::Instant::now() >= deadline {
            return Err("the write was not answered and echoed within ten seconds".to_owned());
        }
        let frame = tokio::time::timeout_at(deadline, client.recv())
            .await
            .map_err(|_| "the write was not answered and echoed within ten seconds".to_owned())?
            .map_err(|error| format!("the connection ended: {error}"))?;
        let elapsed = started.elapsed();
        match &frame {
            ControlFrame::Response(response) if response.request_id == request_id => {
                match &response.outcome {
                    Outcome::Ok(value) => {
                        answer = Some(
                            value
                                .to_typed::<kr_protocol::input::InputWriteResult>()
                                .map_err(|error| format!("the answer did not decode: {error}"))?,
                        );
                    }
                    Outcome::Error(error) => {
                        return Err(format!("the write was refused: {}", error.message));
                    }
                }
            }
            ControlFrame::Response(_) => {
                return Err("an answer to another request arrived".to_owned());
            }
            _ => {
                let bytes = output_bytes(&frame)?;
                *printed += bytes.len() as u64;
                if echoed.is_none() && bytes.contains(&wanted) {
                    echoed = Some(elapsed);
                }
            }
        }
    }
    Ok((
        answer.ok_or_else(|| "an answer".to_owned())?,
        echoed.ok_or_else(|| "an echo".to_owned())?,
    ))
}
