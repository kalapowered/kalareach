//! The description host under managed shell sessions, with its model's files linked and the model
//! never loaded.
//!
//! The daemon runs in this process, with the real description program placed behind a wrapper that
//! pins it to four processors and the model's files linked into its state folder. A reserve no host
//! has free is then raised through the test route, before any session exists, so the host pauses
//! for the memory reserve and nothing is ever loaded. Each managed zsh session has the writer's
//! command line typed into its shell, which is how the shell's own hook reports a command and its
//! directory to the host, so every session holds one queued job; one more session only echoes, has
//! no integration and queues none.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kr_controller::describe::Figures;
use kr_controller::service::Controller;
use kr_describe::profile::catalogue::Catalogue;
use kr_describe::resource::Signal;
use kr_describe::resource::platform::read_conditions;
use kr_ipc::client::LocalClient;
use kr_ipc::testing::started_environment::StartedEnvironment;
use kr_perf::record;
use kr_protocol::describe::{
    DescriptionConfigureParams, DescriptionSetup, DescriptionSetupParams, SessionDescribeParams,
    SessionDescribeResult,
};
use kr_protocol::envelope::ActionTarget;
use kr_protocol::ids::{ActionId, SessionId};
use kr_protocol::local::LocalClientKind;
use kr_protocol::method::Method;
use kr_protocol::scalars::Nullable;
use kr_protocol::session::{SessionCreateResult, ShellMode};
use kr_shell_integration::contract::qualification::ShellKind;
use kr_shell_integration::host::package::PackageSet;
use kr_shell_integration::host::startup::{ENTRY_WRITTEN, EntryRecord, HomeLayout, entry, install};

#[path = "../../perf/tests/stress_harness/mod.rs"]
#[expect(
    dead_code,
    reason = "the harness serves other measurements too, and this one uses part of it"
)]
mod stress_harness;

use stress_harness::{
    Host, Options, Reader, Run, Staged, View, build, built, placing, stage, teardown, within,
};

/// The file the step keeps its record in.
const RECORD: &str = "kr-perf-stress-descriptions.md";

/// The rate, in bytes a second, the typed command line gives the writer.
const WRITER_RATE: u64 = 1024;

/// Two of the host's debounce periods, which the sessions are left for before they are read again.
const DEBOUNCE_TWICE: Duration = Duration::from_secs(5);

/// How long setup is given.
const SETUP_GUARD: Duration = Duration::from_secs(180);

/// How long the host is given to settle before the reserve is raised.
const SETTLE_GUARD: Duration = Duration::from_secs(30);

/// How long the host is given to take the raised reserve.
const RAISE_GUARD: Duration = Duration::from_secs(30);

/// How long every managed session is given to show a queued job, counted from the end of the last
/// create, so the attaches and the typing are inside it.
const QUEUED_GUARD: Duration = Duration::from_secs(60);

/// A reserve no host has free.
const RAISED_RESERVE: u64 = u64::MAX / 2;

/// The program that pins the model to its processors.
const TASKSET: &str = "taskset";

/// How long the creates are given for `sessions` sessions and the echoing one.
fn creates_guard(sessions: usize) -> Duration {
    Duration::from_secs(30 + 5 * count(sessions + 1))
}

fn count(sessions: usize) -> u64 {
    u64::try_from(sessions).unwrap_or(u64::MAX)
}

fn seconds(duration: Duration) -> String {
    format!("{:.1} s", duration.as_secs_f64())
}

// What the host must have, found before anything is made.

/// What this host gives the case.
struct Needs {
    /// The prefix the managed shell packages are installed under.
    shell_packages: PathBuf,
    /// The first four processors this process may run on, which the model is pinned to.
    cpus: Vec<usize>,
    /// The model's files by name, each as the canonical path of the cached file.
    files: Vec<(String, PathBuf)>,
}

/// Whether the run promises that what `variable` names is here, so that a host without it fails.
fn required(variable: &str) -> bool {
    std::env::var(variable).is_ok_and(|value| value == "1")
}

/// The processors this process may run on, in the order `Cpus_allowed_list` gives them.
fn processors_allowed() -> Result<Vec<usize>, String> {
    let status = std::fs::read_to_string("/proc/self/status")
        .map_err(|error| format!("/proc/self/status: {error}"))?;
    let list = status
        .lines()
        .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))
        .ok_or_else(|| "/proc/self/status has no Cpus_allowed_list".to_owned())?;
    let number = |text: &str| {
        text.trim()
            .parse::<usize>()
            .map_err(|error| format!("Cpus_allowed_list {list:?}: {error}"))
    };
    let mut cpus = Vec::new();
    for part in list.trim().split(',').filter(|part| !part.is_empty()) {
        match part.split_once('-') {
            Some((first, last)) => cpus.extend(number(first)?..=number(last)?),
            None => cpus.push(number(part)?),
        }
    }
    Ok(cpus)
}

/// Where the benchmark keeps the model's files: `KR_DESCRIBE_CACHE`, or this platform's default.
fn cache_directory() -> Option<PathBuf> {
    if let Some(given) = std::env::var_os("KR_DESCRIBE_CACHE").filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(given));
    }
    let home = PathBuf::from(std::env::var_os("HOME")?);
    Some(if cfg!(target_os = "macos") {
        home.join("Library/Caches/kalareach-describe")
    } else {
        home.join(".cache/kalareach-describe")
    })
}

/// The selected profile's files in the cache, each of exactly the size the profile names.
fn model_files(catalogue: &Catalogue) -> Result<Vec<(String, PathBuf)>, String> {
    let cache = cache_directory().ok_or_else(|| "this host has no home directory".to_owned())?;
    let mut files = Vec::new();
    for asset in catalogue.default_profile().assets() {
        let path = cache.join(&asset.file_name);
        let size = std::fs::metadata(&path).map(|about| about.len()).ok();
        if size != Some(asset.bytes) {
            return Err(format!(
                "{} is {} and the profile names {} bytes",
                path.display(),
                size.map_or_else(|| "absent".to_owned(), |size| format!("{size} bytes")),
                asset.bytes
            ));
        }
        let canonical =
            std::fs::canonicalize(&path).map_err(|error| format!("{}: {error}", path.display()))?;
        println!(
            "model file: {} ({} bytes)",
            canonical.display(),
            asset.bytes
        );
        files.push((asset.file_name.clone(), canonical));
    }
    Ok(files)
}

/// The prefix packages are installed under: `KR_SHELL_PACKAGES`, then `KR_SHELL_PREFIX`, then the
/// default for this platform.
fn package_prefix() -> PathBuf {
    for variable in ["KR_SHELL_PACKAGES", "KR_SHELL_PREFIX"] {
        if let Some(value) = std::env::var_os(variable).filter(|value| !value.is_empty()) {
            return PathBuf::from(value);
        }
    }
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    if let Some(cache) = std::env::var_os("XDG_CACHE_HOME").filter(|value| !value.is_empty()) {
        PathBuf::from(cache).join("kalareach/shells")
    } else {
        home.join(".cache/kalareach/shells")
    }
}

/// Finds the managed zsh package: its pointer, its identity record and the binary the record
/// names, and returns the prefix it is installed under.
fn managed_zsh() -> Result<PathBuf, String> {
    let prefix = package_prefix();
    let pointer = prefix.join("zsh").join("current");
    let identity = std::fs::read_to_string(&pointer)
        .map_err(|error| format!("{}: {error}", pointer.display()))?
        .trim()
        .to_owned();
    let record_path = prefix
        .join("zsh")
        .join(&identity)
        .join("kr-shell-identity.json");
    let record: serde_json::Value = std::fs::read(&record_path)
        .map_err(|error| format!("{}: {error}", record_path.display()))
        .and_then(|bytes| {
            serde_json::from_slice(&bytes)
                .map_err(|error| format!("{}: {error}", record_path.display()))
        })?;
    let executable = record["shell"]["executable"]
        .as_str()
        .map(PathBuf::from)
        .ok_or_else(|| format!("{} names no executable", record_path.display()))?;
    if !executable.is_file() {
        return Err(format!("{} is not installed", executable.display()));
    }
    println!(
        "managed zsh package: prefix {} (build {identity})",
        prefix.display()
    );
    Ok(prefix)
}

/// What this host gives the case, or none after a line that says why the case did not run. The
/// model's files and the shell package fail the case instead where the run promises them.
fn needs() -> Option<Needs> {
    let cpus = match processors_allowed() {
        Ok(cpus) if cpus.len() >= 4 => cpus,
        Ok(cpus) => {
            println!(
                "skipped: not run here, {} processors in this test's allowed list, and the inference program is given four",
                cpus.len()
            );
            return None;
        }
        Err(reason) => {
            println!(
                "skipped: not run here, the processors this test may use are unread ({reason})"
            );
            return None;
        }
    };
    let catalogue = Catalogue::builtin().expect("the profiles this build ships");
    let files = match model_files(&catalogue) {
        Ok(files) => files,
        Err(reason) => {
            assert!(
                !required("KR_REQUIRE_DESCRIBE_WEIGHTS"),
                "KR_REQUIRE_DESCRIBE_WEIGHTS=1 and the model's files are not here: {reason}"
            );
            println!("skipped: no model files ({reason})");
            return None;
        }
    };
    let shell_packages = match managed_zsh() {
        Ok(prefix) => prefix,
        Err(reason) => {
            assert!(
                !required("KR_REQUIRE_SHELL_PACKAGES"),
                "KR_REQUIRE_SHELL_PACKAGES=1 and the managed zsh package is not here: {reason}"
            );
            println!("skipped: no managed zsh package ({reason})");
            return None;
        }
    };
    Some(Needs {
        shell_packages,
        cpus: cpus.into_iter().take(4).collect(),
        files,
    })
}

// Guards, and what a count leaves for the case.

/// One guard's outcome.
struct Guard {
    id: &'static str,
    passed: bool,
    /// The assertion's message: it begins with the identifier and names the figure and its bound.
    said: String,
    /// The record's verdict line.
    verdict: String,
}

/// Every guard, in the order the case asserts them.
const GUARD_IDS: [&str; 4] = ["W1", "W2", "W3a", "W3"];

/// What a count keeps until the case body drops it, which ends the host tree.
enum Kept {
    Nothing,
    /// The tree with its programs placed, when the daemon never started.
    Staged(Staged),
    /// The host, whose tree goes before its daemon does.
    Host(Host),
}

impl Kept {
    /// Where the host tree stands, when there is one.
    fn root(&self) -> Option<&Path> {
        match self {
            Self::Nothing => None,
            Self::Staged(staged) => Some(staged.temp.root()),
            Self::Host(host) => Some(host.temp.root()),
        }
    }
}

/// What a count leaves for the case body, which writes the record, asserts, and then drops it.
struct CountRun {
    /// The record's lines, before the guards' verdict lines.
    lines: Vec<String>,
    guards: Vec<Guard>,
    tree: Kept,
}

impl CountRun {
    fn new() -> Self {
        Self {
            lines: Vec::new(),
            guards: GUARD_IDS
                .iter()
                .map(|&id| Guard {
                    id,
                    passed: false,
                    said: format!("{id}: this guard was never reached"),
                    verdict: format!("  verdict {id} not reached ... not valid: {id}"),
                })
                .collect(),
            tree: Kept::Nothing,
        }
    }

    /// Records a guard's outcome. `figure` says what was measured against what bound; an `Err`
    /// carries what follows `not valid: ` in the verdict line.
    fn judge(&mut self, id: &str, words: &str, figure: &str, outcome: Result<(), String>) {
        let guard = self
            .guards
            .iter_mut()
            .find(|guard| guard.id == id)
            .unwrap_or_else(|| unreachable!("every guard is listed"));
        match outcome {
            Ok(()) => {
                guard.passed = true;
                guard.said = format!("{id}: {figure}");
                guard.verdict = format!("  verdict {id} {words}: {figure} ... met");
            }
            Err(tail) => {
                guard.passed = false;
                guard.said = format!("{id}: {figure}; not valid: {tail}");
                guard.verdict = format!("  verdict {id} {words}: {figure} ... not valid: {tail}");
            }
        }
    }

    /// Records a guard whose phase did not run because an earlier one failed.
    fn skip(&mut self, id: &str, because: &str) {
        self.judge(
            id,
            "not run",
            &format!("not run because {because}"),
            Err(format!("{id}: not run because {because}")),
        );
    }

    fn passed(&self, id: &str) -> bool {
        self.guards
            .iter()
            .find(|guard| guard.id == id)
            .is_some_and(|guard| guard.passed)
    }

    fn said(&self, id: &str) -> &str {
        self.guards
            .iter()
            .find(|guard| guard.id == id)
            .map_or("unknown guard", |guard| guard.said.as_str())
    }
}

// Reading the host.

/// Reads the host's figures every 100 ms from before the settle, and keeps the last reading in a
/// watch value. It never reads a session's description, which takes the store lock the host's
/// publications take.
struct Poller {
    latest: tokio::sync::watch::Receiver<Option<Figures>>,
    task: tokio::task::JoinHandle<()>,
}

impl Poller {
    fn start(controller: Arc<Controller>) -> Self {
        let (sender, latest) = tokio::sync::watch::channel(None);
        let task = tokio::spawn(async move {
            let mut every = tokio::time::interval(Duration::from_millis(100));
            every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                every.tick().await;
                let Some(figures) = controller.descriptions().figures() else {
                    continue;
                };
                if sender.send(Some(figures)).is_err() {
                    break;
                }
            }
        });
        Self { latest, task }
    }

    /// The last reading.
    fn latest(&self) -> Option<Figures> {
        *self.latest.borrow()
    }
}

impl Drop for Poller {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn figures_of(controller: &Controller) -> Result<Figures, String> {
    controller
        .descriptions()
        .figures()
        .ok_or_else(|| "the daemon runs no description host".to_owned())
}

async fn connect(host: &Host) -> Result<LocalClient, String> {
    let endpoint = host.daemon()?;
    within("the connection to the daemon", async {
        LocalClient::connect(&endpoint, LocalClientKind::Cli, build())
            .await
            .map_err(|error| format!("connect to the daemon: {error}"))
    })
    .await
}

/// Reads one session's title and description at the daemon's local socket.
async fn describe(
    client: &mut LocalClient,
    session_id: SessionId,
) -> Result<SessionDescribeResult, String> {
    within("a session describe", async {
        client
            .request(
                Method::SessionDescribe,
                &SessionDescribeParams { session_id },
            )
            .await
            .map_err(|error| format!("the describe call: {error}"))?
            .map_err(|error| format!("the describe was refused: {error}"))?
            .to_typed()
            .map_err(|error| format!("the describe result: {error}"))
    })
    .await
}

/// Calls `description.configure` as a person does, and returns what setup then shows.
async fn configure(
    host: &Host,
    enabled: Option<bool>,
    on_battery: Option<bool>,
) -> Result<DescriptionSetup, String> {
    let mut client = connect(host).await?;
    within("description.configure", async {
        client
            .mutate(
                Method::DescriptionConfigure,
                ActionId::new(kr_ipc::new_uuid()),
                ActionTarget::environment(host.temp.environment_id()),
                &DescriptionConfigureParams {
                    enabled: Nullable(enabled),
                    on_battery: Nullable(on_battery),
                },
            )
            .await
            .map_err(|error| format!("the configure call: {error}"))?
            .map_err(|error| format!("the daemon refused: {error}"))?
            .to_typed()
            .map_err(|error| format!("the configure result: {error}"))
    })
    .await
}

/// Reads what `description.setup` shows.
async fn setup_shown(client: &mut LocalClient) -> Result<DescriptionSetup, String> {
    within("description.setup", async {
        client
            .request(Method::DescriptionSetup, &DescriptionSetupParams {})
            .await
            .map_err(|error| format!("the setup call: {error}"))?
            .map_err(|error| format!("the setup was refused: {error}"))?
            .to_typed()
            .map_err(|error| format!("the setup result: {error}"))
    })
    .await
}

// Setup.

/// The command line that starts the writer, as a person types it into a shell.
fn writer_command(writer: &Path) -> String {
    format!("'{}' {WRITER_RATE}\n", writer.display())
}

/// Records the install of zsh's startup entry for the sessions' home, as `kr shell install` leaves
/// it: the entry in the home's `.zshrc`, which sources the package's own startup file, and that
/// file in the installation's record. A managed create is refused without it, because a shell that
/// never read the entry would never open its bridge to the session.
fn install_the_startup_entry(tree: &teardown::Tree, shell_packages: &Path) -> Result<(), String> {
    let refused = |what: &'static str| {
        move |error: &dyn std::fmt::Debug| format!("the shell's startup entry: {what}: {error:?}")
    };
    let packages = PackageSet::discover_release(shell_packages)
        .map_err(|error| refused("the installed packages")(&error))?;
    let package = packages
        .select(Some("zsh"))
        .map_err(|error| refused("the zsh package")(&error))?;
    let layout = HomeLayout {
        home: StartedEnvironment::within(tree.root()).home().to_path_buf(),
        zdotdir: None,
        xdg_config_home: None,
        powershell: None,
    };
    let targets = layout.targets(ShellKind::Zsh);
    let files: Vec<PathBuf> = targets.iter().map(|target| target.path.clone()).collect();
    let record = EntryRecord::in_state_directory(tree.environment().state_root());
    let root = tree.root();
    let writers =
        kr_ipc::install::hold_writers(&kr_ipc::install::Writing::in_roots(root, root), &mut || {})
            .map_err(|error| refused("the writers")(&error))?;
    let permit = writers
        .permit(&ENTRY_WRITTEN)
        .map_err(|error| refused("the permit")(&error))?;
    let held = record
        .hold(&permit)
        .map_err(|error| refused("the record")(&error))?;
    held.add(ShellKind::Zsh, &files)
        .map_err(|error| refused("the files")(&error))?;
    for target in &targets {
        let body = entry(target, &package.startup_entry(), false)
            .map_err(|error| refused("the entry's text")(&error))?;
        install(&target.path, &body, &target.placement, &record)
            .map_err(|error| refused("the entry")(&error))?;
    }
    Ok(())
}

/// Fails when this host has less free memory than the model and the reserve need: 4,096 MiB and
/// the larger of 1,024 MiB and a fifth of the memory.
fn free_memory_check() -> Result<(), String> {
    const MIB: u64 = 1024 * 1024;
    let conditions = read_conditions();
    let (Signal::Qualified(physical), Signal::Qualified(available)) = (
        conditions.physical_memory_bytes,
        conditions.available_memory_bytes,
    ) else {
        return Err("free memory could not be read".to_owned());
    };
    let need = 4096 * MIB + (physical / 5).max(1024 * MIB);
    if available < need {
        return Err(format!(
            "free memory {} MiB below the need {} MiB",
            available / MIB,
            need / MIB
        ));
    }
    Ok(())
}

/// Finds `taskset` in the two places a system keeps it, by absolute path.
fn taskset_path() -> Result<PathBuf, String> {
    ["/usr/bin", "/bin"]
        .iter()
        .map(|directory| Path::new(directory).join(TASKSET))
        .find(|path| path.is_file())
        .ok_or_else(|| "taskset not found in /usr/bin or /bin".to_owned())
}

/// Adds the time one setup step took, and starts the next one's clock.
fn took(lines: &mut Vec<String>, step: &str, since: &mut Instant) {
    lines.push(format!("  setup step {step}: {}", seconds(since.elapsed())));
    *since = Instant::now();
}

/// Places and starts, before the daemon starts, everything the model's process needs: the real
/// program, the wrapper that pins it, and the links to the model's files.
async fn prepare(staged: &Staged, needs: &Needs, lines: &mut Vec<String>) -> Result<(), String> {
    let mut since = Instant::now();
    let root = staged.temp.root().to_path_buf();
    let source = built("kr-describe-inference").map_err(|failure| failure.to_string())?;
    let real = root.join("kr-describe-inference-real");
    placing({
        let real = real.clone();
        move || kr_ipc::testing::place_and_start_once(&source, &real, &["--version"])
    })
    .await
    .map_err(|failure| failure.to_string())?;
    took(
        lines,
        "the real inference program placed and started with --version",
        &mut since,
    );

    // The daemon starts the program with an empty environment, so the wrapper names its
    // interpreter and `taskset` by absolute path: a start that inherits this test's search path
    // would not show that the daemon's start finds them.
    let taskset = taskset_path()?;
    let cpus = needs
        .cpus
        .iter()
        .map(usize::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let text = format!(
        "#!/bin/sh\nexec {} -c {cpus} {} \"$@\"\n",
        taskset.display(),
        real.display()
    );
    lines.push(format!("  wrapper text: {text:?}"));
    // The daemon looks for the program beside its worker.
    let wrapper = staged.worker.with_file_name("kr-describe-inference");
    let text_file = root.join("kr-describe-inference.text");
    std::fs::write(&text_file, text).map_err(|error| format!("writing the wrapper: {error}"))?;
    placing({
        let (text_file, wrapper) = (text_file.clone(), wrapper.clone());
        move || kr_ipc::testing::place_and_start_once(&text_file, &wrapper, &["--version"])
    })
    .await
    .map_err(|failure| failure.to_string())?;
    std::fs::remove_file(&text_file)
        .map_err(|error| format!("removing the wrapper's text: {error}"))?;
    took(
        lines,
        "the wrapper placed and started with --version",
        &mut since,
    );

    let catalogue = Catalogue::builtin().map_err(|error| format!("the profiles: {error}"))?;
    let files: Vec<(&str, &Path)> = needs
        .files
        .iter()
        .map(|(name, path)| (name.as_str(), path.as_path()))
        .collect();
    let state_dir = staged.temp.environment().state_dir().to_path_buf();
    kr_controller::describe::hooks::link_assets(&state_dir, &catalogue, &files)
        .map_err(|error| format!("link_assets: {error}"))?;
    took(lines, "the model's files linked", &mut since);
    Ok(())
}

/// Starts the daemon and gives it the environment its sessions' shells run in.
async fn start_daemon(staged: Staged, lines: &mut Vec<String>) -> Result<Host, String> {
    let since = Instant::now();
    let host = staged
        .start()
        .await
        .map_err(|failure| failure.to_string())?;
    host.controller
        .set_host_environment(StartedEnvironment::within(host.temp.root()).host_variables());
    lines.push(format!(
        "  setup step the daemon started: {}",
        seconds(since.elapsed())
    ));
    Ok(host)
}

/// Setup: the free-memory check, the staged tree, the programs, the wrapper, the links and the
/// daemon. The tree is left in `tree` as far as it got, so that it outlives a failure.
async fn set_up(needs: &Needs, tree: &mut Kept, lines: &mut Vec<String>) -> Result<(), String> {
    free_memory_check()?;
    let writer = built("kr-perf-writer").map_err(|failure| failure.to_string())?;
    let staged = stage(Options {
        writer: &writer,
        shell_packages: Some(&needs.shell_packages),
    })
    .await
    .map_err(|failure| failure.to_string())?;
    let prepared = prepare(&staged, needs, lines).await;
    *tree = Kept::Staged(staged);
    prepared?;
    let Kept::Staged(staged) = std::mem::replace(tree, Kept::Nothing) else {
        unreachable!("the tree was just staged");
    };
    let host = start_daemon(staged, lines).await?;
    *tree = Kept::Host(host);
    if let Kept::Host(host) = tree {
        install_the_startup_entry(&host.temp, &needs.shell_packages)?;
    }
    Ok(())
}

// The count.

/// The sessions a count made.
struct Sessions {
    managed: Vec<SessionCreateResult>,
    echoing: SessionCreateResult,
}

/// Waits until the host has taken a conditions reading and shows no pause: no reason in force for
/// two seconds running (the host pauses as unread until its first reading, and shows none for a
/// moment before its first turn), the model's files held and setup offered. Then raises the
/// reserve and waits for the host to take it. Returns what the record says of both.
async fn settle_and_raise(
    host: &Host,
    poller: &Poller,
    lines: &mut Vec<String>,
) -> (String, Result<(), String>) {
    lines.push(format!(
        "  conditions as the daemon reads them: {:?}",
        read_conditions()
    ));
    let began = Instant::now();
    let settled = async {
        // A path a person takes: a host that reads its power as unqualified would pause as
        // `battery`, which hides the pause under test.
        configure(host, None, Some(true)).await?;
        let mut client = connect(host).await?;
        let mut quiet_since: Option<Instant> = None;
        loop {
            let figures = poller.latest();
            let offered = setup_shown(&mut client).await?.offered;
            let calm = figures.is_some_and(|figures| {
                figures.reason_in_force.is_none() && figures.assets_held && offered
            });
            match (calm, quiet_since) {
                (true, Some(since)) if since.elapsed() >= Duration::from_secs(2) => return Ok(()),
                (true, None) => quiet_since = Some(Instant::now()),
                (false, _) => quiet_since = None,
                (true, Some(_)) => {}
            }
            if began.elapsed() >= SETTLE_GUARD {
                return Err(format!(
                    "W2: no settled host within {}: reason in force {:?}, assets held {:?}, setup offered {offered}",
                    seconds(SETTLE_GUARD),
                    figures.map(|figures| figures.reason_in_force.map(|reason| reason.as_str())),
                    figures.map(|figures| figures.assets_held),
                ));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
    .await;
    let settled_in = began.elapsed();
    let raising = Instant::now();
    host.controller
        .set_description_reserve(Some(RAISED_RESERVE));
    let taken = host
        .controller
        .descriptions()
        .until_host_has_taken_what_was_posted_within(RAISE_GUARD)
        .await;
    let raised_in = raising.elapsed();
    let figure = format!(
        "settled after {} of {}, reserve raised and taken after {} of {}",
        seconds(settled_in),
        seconds(SETTLE_GUARD),
        seconds(raised_in),
        seconds(RAISE_GUARD)
    );
    let outcome = settled.and_then(|()| {
        if taken {
            Ok(())
        } else {
            Err(format!(
                "W2: the host did not take the raised reserve within {}",
                seconds(RAISE_GUARD)
            ))
        }
    });
    (figure, outcome)
}

/// Creates the managed sessions and the echoing one, each with the time left in the guard.
async fn create_sessions(host: &Host, run: &mut Run, sessions: usize) -> Result<Sessions, String> {
    let guard = creates_guard(sessions);
    let began = Instant::now();
    let left = || guard.saturating_sub(began.elapsed());
    let mut managed = Vec::with_capacity(sessions);
    for _ in 0..sessions {
        let created = tokio::time::timeout(left(), run.create(host, ShellMode::Managed, "zsh"))
            .await
            .map_err(|_| format!("a managed create met the guard of {}", seconds(guard)))??;
        managed.push(created);
    }
    let echo_root = host.echo_root.display().to_string();
    let echoing = tokio::time::timeout(
        left(),
        run.create(host, ShellMode::NativeCompat, &echo_root),
    )
    .await
    .map_err(|_| format!("the echoing create met the guard of {}", seconds(guard)))??;
    Ok(Sessions { managed, echoing })
}

/// One session as `session.describe` shows it.
fn standing(kind: &str, session_id: SessionId, shown: &SessionDescribeResult) -> String {
    format!(
        "  {kind} session {session_id}: queued_age_ms {:?}, title {:?} ({:?}), provenance {:?}",
        shown.queued_age_ms.0.map(|age| age.get()),
        shown.title,
        shown.source,
        shown.provenance.0,
    )
}

/// Attaches a view to every session and types the writer into each managed shell, then reads every
/// session until each managed one shows a queued job and the host tracks every session, counted
/// from `created_at`. Waits two debounce periods and reads again.
///
/// Returns the views' readers, which hold the sessions' connections open and read what they are
/// sent, the figure W3 is judged by, and whether every managed session held a queued job, the
/// echoing one none, and nothing moved.
async fn queue_the_jobs(
    host: &Host,
    poller: &Poller,
    sessions: &Sessions,
    created_at: Instant,
    lines: &mut Vec<String>,
) -> Result<(Vec<Reader>, String, bool), String> {
    let mut readers = Vec::new();
    let command = writer_command(&host.writer);
    for created in &sessions.managed {
        let mut view = View::attach(host, created, true).await?;
        view.type_in(command.as_bytes()).await?;
        readers.push(Reader::spawn(view));
    }
    readers.push(Reader::spawn(
        View::attach(host, &sessions.echoing, false).await?,
    ));
    lines.push(format!("  writer command line as typed: {command:?}"));

    let managed: Vec<SessionId> = sessions
        .managed
        .iter()
        .map(|created| created.session.session_id)
        .collect();
    let echoing = sessions.echoing.session.session_id;
    let expected = managed.len() + 1;
    let mut client = connect(host).await?;
    // Counted from the end of the last create, not from the end of the typing: the attaches and
    // the typing are inside the guard.
    let (queued, tracked) = loop {
        let mut queued = 0;
        for &session_id in &managed {
            if describe(&mut client, session_id)
                .await?
                .queued_age_ms
                .0
                .is_some()
            {
                queued += 1;
            }
        }
        let tracked = poller.latest().map_or(0, |figures| figures.sessions);
        if (queued == managed.len() && tracked == expected) || created_at.elapsed() >= QUEUED_GUARD
        {
            break (queued, tracked);
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    };
    let queued_in = created_at.elapsed();
    let replaced_first = figures_of(&host.controller)?.jobs.replaced;
    tokio::time::sleep(DEBOUNCE_TWICE).await;
    let mut still_queued = 0;
    for (index, &session_id) in managed.iter().enumerate() {
        let shown = describe(&mut client, session_id).await?;
        if shown.queued_age_ms.0.is_some() {
            still_queued += 1;
        }
        // No assertion says that a title names the writer: every managed session's title is its
        // working directory's name, so what shows the writer is the queue.
        lines.push(standing(&format!("managed {index}"), session_id, &shown));
    }
    let echo_shown = describe(&mut client, echoing).await?;
    lines.push(standing("echoing", echoing, &echo_shown));
    let echo_queued = echo_shown.queued_age_ms.0.is_some();
    let replaced_last = figures_of(&host.controller)?.jobs.replaced;
    let figure = format!(
        "{queued} of {} sessions hold a queued job after {} of {}, {still_queued} after {} more, the echoing session holds {}, the host tracks {tracked} of {expected} sessions, jobs.replaced {replaced_first} then {replaced_last}",
        managed.len(),
        seconds(queued_in),
        seconds(QUEUED_GUARD),
        seconds(DEBOUNCE_TWICE),
        if echo_queued { "one" } else { "none" },
    );
    let held = queued == managed.len()
        && still_queued == managed.len()
        && tracked == expected
        && !echo_queued
        && replaced_first == replaced_last;
    Ok((readers, figure, held))
}

/// Everything a count does once its daemon runs.
async fn measure(run: &mut CountRun, host: &Host, sessions: usize) {
    let poller = Poller::start(Arc::clone(&host.controller));
    let (figure, outcome) = settle_and_raise(host, &poller, &mut run.lines).await;
    run.judge("W2", "settle and raise", &figure, outcome);

    let mut sessions_run = Run::default();
    let created_began = Instant::now();
    let created = create_sessions(host, &mut sessions_run, sessions).await;
    let created_at = Instant::now();
    let figure = format!(
        "{} sessions in {} of {}",
        sessions + 1,
        seconds(created_at.duration_since(created_began)),
        seconds(creates_guard(sessions))
    );
    let created = match created {
        Ok(created) if created_at.duration_since(created_began) <= creates_guard(sessions) => {
            run.judge("W3a", "creates", &figure, Ok(()));
            Some(created)
        }
        Ok(_) => {
            run.judge("W3a", "creates", &figure, Err("W3a".to_owned()));
            None
        }
        Err(why) => {
            run.judge("W3a", "creates", &figure, Err(format!("W3a: {why}")));
            None
        }
    };
    let Some(created) = created else {
        run.skip("W3", "W3a failed");
        return;
    };

    match queue_the_jobs(host, &poller, &created, created_at, &mut run.lines).await {
        Ok((_readers, figure, held)) => {
            let outcome = if held { Ok(()) } else { Err("W3".to_owned()) };
            run.judge("W3", "queued jobs", &figure, outcome);
        }
        Err(why) => run.judge(
            "W3",
            "queued jobs",
            "the sessions could not be read",
            Err(format!("W3: {why}")),
        ),
    }
}

/// One count: everything from setup to the sessions' queued jobs, with each guard recorded and no
/// panic.
async fn count_run(sessions: usize, needs: &Needs) -> CountRun {
    let mut run = CountRun::new();
    let mut lines = Vec::new();
    let began = Instant::now();
    let outcome = set_up(needs, &mut run.tree, &mut lines).await;
    let figure = format!(
        "programs placed and started once, wrapper written, the model's files linked and the daemon started in {} of {}",
        seconds(began.elapsed()),
        seconds(SETUP_GUARD)
    );
    run.lines = lines;
    let outcome = outcome.and_then(|()| {
        if began.elapsed() <= SETUP_GUARD {
            Ok(())
        } else {
            Err("setup took longer than its guard".to_owned())
        }
    });
    let setup_failed = outcome.is_err();
    run.judge(
        "W1",
        "setup",
        &figure,
        outcome.map_err(|why| format!("W1: {why}")),
    );
    match std::mem::replace(&mut run.tree, Kept::Nothing) {
        Kept::Host(host) if !setup_failed => {
            measure(&mut run, &host, sessions).await;
            run.tree = Kept::Host(host);
        }
        tree => {
            run.tree = tree;
            for id in ["W2", "W3a", "W3"] {
                run.skip(id, "W1 failed");
            }
        }
    }
    run
}

/// Writes the record: the block of the count's setup, with the guards' verdict lines.
fn write_record(sessions: usize, run: &CountRun) {
    let mut lines = vec![
        format!("  {sessions} managed zsh sessions with a typed writer, and the keystroke session."),
        "  This step's daemon is a test build: the controller's `testing` feature turns on the testing features of kr-client, kr-describe, kr-ipc, kr-transport and kr-voice, kr-worker's `manager-stand-in` and kr-project's `git-fixtures`, and two seams run in the measured path, a creation note at each process start and a pause check at each turn that publishes a description.".to_owned(),
    ];
    lines.extend(run.lines.iter().cloned());
    if let Some(root) = run.tree.root() {
        lines.push(format!("  host tree: {}", root.display()));
    }
    lines.extend(run.guards.iter().map(|guard| guard.verdict.clone()));
    record::report(
        RECORD,
        &format!("KR-PERF-009 setup and end at {sessions} sessions"),
        &lines,
    );
}

/// KR-PERF-009
/// KR-PERF-003
/// KR-REQ-22.10
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "starts a daemon and real shells; runs on the build host in a namespace of its own"]
async fn descriptions_under_stress_at_01_sessions() {
    if cfg!(target_os = "macos") {
        println!("skipped: not run here, this host does not run the inference program");
        return;
    }
    let Some(needs) = needs() else {
        return;
    };
    let run = count_run(1, &needs).await;
    write_record(1, &run);
    assert!(run.passed("W1"), "{}", run.said("W1"));
    assert!(run.passed("W2"), "{}", run.said("W2"));
    assert!(run.passed("W3a"), "{}", run.said("W3a"));
    assert!(run.passed("W3"), "{}", run.said("W3"));
    drop(run);
}

/// KR-PERF-009
/// KR-PERF-003
/// KR-REQ-22.10
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "starts a daemon and real shells; runs on the build host in a namespace of its own"]
async fn descriptions_under_stress_at_05_sessions() {
    if cfg!(target_os = "macos") {
        println!("skipped: not run here, this host does not run the inference program");
        return;
    }
    let Some(needs) = needs() else {
        return;
    };
    let run = count_run(5, &needs).await;
    write_record(5, &run);
    assert!(run.passed("W1"), "{}", run.said("W1"));
    assert!(run.passed("W2"), "{}", run.said("W2"));
    assert!(run.passed("W3a"), "{}", run.said("W3a"));
    assert!(run.passed("W3"), "{}", run.said("W3"));
    drop(run);
}
