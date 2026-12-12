//! `kr-hook launch`, against the worker's own command backends.
//!
//! This test process plays the root shell: it establishes a backend the way the session does when
//! the shell asks to resolve an integrated invocation, and starts the launcher as its own child,
//! as the shell's executor does, with the answer's variable in that child only. The program is the
//! system's bash, reached through a link named `claude` as an installed agent often is, running a
//! short script that writes down what it found the moment it started: the registration, the
//! variable and its argument vector. It is bash itself rather than a copy, because macOS stops a
//! copy of a system program from running, and rather than `/bin/sh`, which on macOS starts another
//! shell in its place.

#![cfg(unix)]

mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::session::{LaunchGroup, View, session};
use common::{LIVENESS, Placed};
use kr_protocol::ids::{ApplicationInstanceId, EnvironmentId};
use kr_protocol::root::{CommandBackend, CwdRevision, PromptGeneration};
use kr_protocol::scalars::Uuid;
use kr_protocol::session::CommandIntegration;
use kr_protocol::session::EnvironmentVariable;
use kr_worker::broker::Broker;
use kr_worker::broker::commands::{
    BackendState, CommandBackends, CommandBackendsConfig, EstablishRequest,
};
use kr_worker::broker::connectors::{ConnectorSources, fixture};
use kr_worker::persistence::JournalHealth;

/// What the program writes the moment it starts, whether it runs a hook, and whether it stays until
/// its test writes the file `HOLD_UNTIL` names.
///
/// With `CHANNEL_REQUEST` set the program plays Claude Code to the channel server it starts after
/// its first hook: it sends the three lines of Claude Code's handshake and one relayed approval,
/// the request once the server has declared the Channels capability, and keeps the server's input
/// open until its test writes the file `CHANNEL_END` names. With `EXEC_AFTER` set it waits for that
/// file before its second hook or its exec, and with `THEN_HOLD` set the program it execs stays
/// until that file exists.
///
/// Each file it waits for is one its test writes, and it waits for one for at least as long as the
/// launcher waits at a test's barrier (6000 polls, each at least 20 ms): a test that stops before
/// it writes the file would otherwise leave its program polling for as long as the machine runs.
///
/// A hook answers at its own deadline, with nothing reported, when the machine keeps it from the
/// worker for that long, and says so on standard error. A run that did is not the hook the program
/// means to make: `hook_loop` makes it again, and what it keeps is the last run's words. The two
/// phrases it looks for are the ones the forwarder writes for that, which the launch gives it. The
/// count of tries only ends a hook that never gets through. The program may be any shell the case
/// names, so the loop is plain Bourne shell, and a nested process or a program this one starts in
/// its place runs the same text.
const SCRIPT: &str = r#"report="$REPORT"
await_file() {
  polls=0
  while [ ! -f "$1" ]; do
    polls=$((polls + 1))
    [ "$polls" -le 6000 ] || exit 3
    sleep 0.02
  done
}
await_text() {
  polls=0
  until grep -q -F -e "$2" "$1" 2>/dev/null; do
    polls=$((polls + 1))
    [ "$polls" -le 6000 ] || exit 3
    sleep 0.02
  done
}
hook_loop='tries=0; while :; do printf "%s" "$1" | "$HOOK" claude-code hook > "$2" 2>&1; grep -q -F -e "$HOOK_DEADLINE_WORDS" -e "$HOOK_ADMISSION_WORDS" "$2" || break; tries=$((tries + 1)); [ "$tries" -le 600 ] || break; done'
run_hook() { eval "$hook_loop"; }
{
  echo "pid=$$"
  if [ -n "$KR_REGISTRATION" ] && [ -f "$KR_REGISTRATION" ]; then
    echo "registered=yes"
    sed 's/^/registration./' "$KR_REGISTRATION"
  else
    echo "registered=no"
  fi
  echo "variable=${KR_REGISTRATION:-none}"
  echo "relaunch=${GEMINI_CLI_NO_RELAUNCH-unset}"
  echo "args=$0|$*"
} > "$report.part" && mv "$report.part" "$report"
if [ -n "$HOOK" ]; then
  if [ -n "$WAIT_FOR" ]; then await_file "$WAIT_FOR"; fi
  if [ -n "$NESTED" ]; then
    /bin/bash -c "$hook_loop" nested "$HOOK_EVENT" "$report.nested"
    echo done > "$report.nested.hooked"
    if [ -n "$THEN_OWN" ]; then await_file "$THEN_OWN"; fi
  fi
  run_hook "$HOOK_EVENT" "$report.hook"
  echo done > "$report.hooked"
  if [ -n "$CHANNEL_REQUEST" ]; then
    {
      printf '%s\n' "$CHANNEL_INITIALIZE"
      await_text "$report.channel" '"claude/channel"'
      printf '%s\n' "$CHANNEL_INITIALIZED" "$CHANNEL_REQUEST"
      await_file "$CHANNEL_END"
    } 2> /dev/null | "$HOOK" claude-code channel > "$report.channel" 2> "$report.channel.err" &
  fi
  if [ -n "$EXEC_AFTER" ]; then await_file "$EXEC_AFTER"; fi
  if [ -n "$AGAIN_AFTER" ]; then
    await_file "$AGAIN_AFTER"
    run_hook "$HOOK_EVENT_2" "$report.hook2"
    echo done > "$report.hooked2"
  fi
  if [ -n "$THEN_EXEC" ]; then
    exec "$THEN_EXEC" -c "$hook_loop"'; echo done > "$REPORT.hooked2"; polls=0; while [ -n "$THEN_HOLD" ] && [ ! -f "$THEN_HOLD" ] && [ "$polls" -le 6000 ]; do polls=$((polls + 1)); sleep 0.02; done; sleep 1; exit 0' other "$HOOK_EVENT_2" "$REPORT.hook2"
  fi
fi
if [ -n "$HOLD_UNTIL" ]; then await_file "$HOLD_UNTIL"; fi
sleep "${LINGER:-0}"
exit 0
"#;

/// A hook's report that a session started, which selects its thread.
const SESSION_START: &str = r#"{"session_id":"4d1c0a57-1b1e-4c3a-9d2e-6a0f0c5b7e11","transcript_path":"/tmp/t.jsonl","cwd":"/tmp","hook_event_name":"SessionStart","source":"startup"}"#;

/// The thread that report selects.
const THREAD: &str = "4d1c0a57-1b1e-4c3a-9d2e-6a0f0c5b7e11";

fn words(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| (*part).to_owned()).collect()
}

/// The program every case runs, and another program that is not it.
fn shells() -> (&'static Path, &'static Path) {
    let bash = Path::new("/bin/bash");
    let another = ["/bin/dash", "/usr/bin/dash", "/bin/zsh", "/usr/bin/zsh"]
        .into_iter()
        .map(Path::new)
        .find(|candidate| {
            std::fs::metadata(candidate).is_ok_and(|metadata| {
                use std::os::unix::fs::MetadataExt as _;
                let bash = std::fs::metadata(bash).expect("bash");
                (metadata.dev(), metadata.ino()) != (bash.dev(), bash.ino())
            })
        })
        .expect("a second shell");
    (bash, another)
}

/// Points `link` at `target` in one step, as an upgrade that replaces a link does.
fn retarget(link: &Path, target: &Path) {
    let staged = link.with_extension("next");
    let _ = std::fs::remove_file(&staged);
    std::os::unix::fs::symlink(target, &staged).expect("the new link");
    std::fs::rename(&staged, link).expect("the link is replaced");
}

/// Writes `staged` over `program`'s own bytes, in the same inode, and puts its modification time
/// back.
///
/// The bytes are written by a process of its own, which starts nothing, and not by this one: this
/// test binary runs its cases on several threads, and a child another thread starts while this one
/// holds the program open for writing is handed a copy of that descriptor and keeps it until its
/// own program takes over, and no process can execute the program while any descriptor holds it
/// open for writing (`kr_ipc::testing::place_program` says the same of placing one). The time is
/// put back through a descriptor opened to read, which the kernel lets the file's owner do.
#[cfg(target_os = "linux")]
fn rewrite_in_place(staged: &Path, program: &Path, modified: std::time::SystemTime) {
    let wrote = std::process::Command::new("dd")
        .arg(format!("if={}", staged.display()))
        .arg(format!("of={}", program.display()))
        .args(["conv=notrunc", "status=none"])
        .stdin(std::process::Stdio::null())
        .status()
        .expect("dd runs");
    assert!(
        wrote.success(),
        "its bytes written back, one changed: {wrote}"
    );
    std::fs::File::open(program)
        .and_then(|file| file.set_modified(modified))
        .expect("its modification time put back");
}

/// A POSIX shell running `script`, with nothing of a surrounding session in its environment.
fn sh(script: &str) -> std::process::Command {
    let mut command = std::process::Command::new("/bin/sh");
    command.arg("-c").arg(script);
    for variable in common::FORWARDER_VARIABLES {
        command.env_remove(variable);
    }
    command
}

/// When a process started, as `ps` reads it, or nothing when there is no such process.
///
/// A process identifier is reused once its process is gone, so a test that means to end a process
/// it did not start itself ends it only while this still says what it said when the process was
/// recorded.
fn started_at(pid: i32) -> Option<String> {
    let output = std::process::Command::new("ps")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .output()
        .expect("ps runs");
    let started = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (!started.is_empty()).then_some(started)
}

/// Whether a process is running, as `ps` reads it: one that has ended and waits to be collected
/// is not.
fn running(pid: i32) -> bool {
    let output = std::process::Command::new("ps")
        .args(["-o", "state=", "-p", &pid.to_string()])
        .output()
        .expect("ps runs");
    let state = String::from_utf8_lossy(&output.stdout);
    let state = state.trim();
    !state.is_empty() && !state.starts_with('Z')
}

/// Waits until a process is stopped.
fn wait_stopped(pid: u32) {
    eventually("the process stopped itself", || {
        std::process::Command::new("ps")
            .args(["-o", "state=", "-p", &pid.to_string()])
            .output()
            .is_ok_and(|output| {
                String::from_utf8_lossy(&output.stdout)
                    .trim_start()
                    .starts_with('T')
            })
    });
}

/// The digest of the program's bytes, which a launch hashes.
fn program_digest() -> kr_protocol::scalars::Digest256 {
    use sha2::Digest as _;

    let bytes = std::fs::read(shells().0).expect("the program's bytes");
    kr_protocol::scalars::Digest256::from_bytes(sha2::Sha256::digest(bytes).into())
}

/// Adds to an installation the signed qualification record that names the program's digest.
fn qualify_the_program(
    mut source: kr_worker::broker::connectors::ConnectorSource,
) -> kr_worker::broker::connectors::ConnectorSource {
    source
        .qualified
        .push(kr_worker::broker::connectors::QualifiedExecutable {
            digest: program_digest(),
            version: fixture::QUALIFIED_VERSION.to_owned(),
        });
    source
}

/// The variables that make the program play Claude Code to its channel server: the three lines of
/// the handshake and the approval it relays, which the channel's server reads from its input.
fn channel_variables() -> Vec<(&'static str, String)> {
    vec![
        (
            "CHANNEL_INITIALIZE",
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": 0,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": {"name": "claude-code", "version": fixture::QUALIFIED_VERSION},
                },
            })
            .to_string(),
        ),
        (
            "CHANNEL_INITIALIZED",
            serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"})
                .to_string(),
        ),
        (
            "CHANNEL_REQUEST",
            serde_json::json!({
                "jsonrpc": "2.0",
                "method": "notifications/claude/channel/permission_request",
                "params": {
                    "request_id": "abcde",
                    "tool_name": "Bash",
                    "description": "Run shell command",
                    "input_preview": "ls -la",
                },
            })
            .to_string(),
        ),
    ]
}

/// The record an instance holds about its approval capability, where it holds one.
fn approval_record(
    shell: &Shell,
    instance: ApplicationInstanceId,
) -> Option<kr_protocol::broker::InstanceCapabilityRecord> {
    shell
        .broker
        .capabilities(instance)
        .record(&kr_protocol::ids::CapabilityId::new("agent.approval").expect("valid"))
        .cloned()
}

/// The instance a program's report names.
fn instance_of(report: &BTreeMap<String, String>) -> ApplicationInstanceId {
    report["registration.instance"]
        .parse()
        .expect("the registration names an instance")
}

/// This test process, the root shell of every launch it starts.
struct Shell {
    /// The process group every launch this shell starts runs in, ended with the shell.
    group: LaunchGroup,
    runtime: tokio::runtime::Runtime,
    broker: Arc<Broker>,
    backends: Arc<CommandBackends>,
    executable: PathBuf,
    other: PathBuf,
    reports: PathBuf,
    generation: std::sync::atomic::AtomicU64,
    /// The session whose attached view hears the launches' announcements, where one was made.
    view: Option<View>,
    /// The admitted connector's package hash.
    package_digest: kr_protocol::scalars::Digest256,
    /// Whether the connector's package passed the worker's check and is admitted. A shell built
    /// for a case that expects the installation says so in its own body; every other shell
    /// asserts it when it is built.
    installed: bool,
    /// The forwarder the installation registers, which a package that installs no bridge of its
    /// own has its hooks run.
    registered: PathBuf,
    // Declared last: the directory is removed after every field above has let go of its files.
    placed: Placed,
}

impl Shell {
    fn new() -> Self {
        Self::with_source(|source| source, false)
    }

    /// A shell whose connector's installation is granted to read files as well.
    fn reading() -> Self {
        Self::with_source(fixture::reading, false)
    }

    /// A shell whose session has an attached view, which the backends announce to.
    fn viewed() -> Self {
        Self::with_source(|source| source, true)
    }

    /// A shell whose connector's signed qualification record names the program every case here
    /// launches, so that a channel of the launched program is served.
    fn qualified() -> Self {
        Self::with_source(qualify_the_program, false)
    }

    /// The same, with an attached view that hears the launches' announcements.
    fn qualified_viewed() -> Self {
        Self::with_source(qualify_the_program, true)
    }

    /// A shell whose connector is the released Gemini CLI package's: it adds no flag and declares
    /// one variable.
    fn gemini() -> Self {
        Self::with_package(
            "gemini",
            |store, forwarder| {
                fixture::package(store, forwarder, &fixture::Shape::gemini_cli(&[]))
                    .expect("the package is written")
            },
            false,
        )
    }

    fn with_source(
        installed: impl FnOnce(
            kr_worker::broker::connectors::ConnectorSource,
        ) -> kr_worker::broker::connectors::ConnectorSource,
        viewed: bool,
    ) -> Self {
        Self::with_package(
            fixture::COMMAND,
            |store, forwarder| {
                installed(
                    fixture::claude_code_package(store, forwarder).expect("the package is written"),
                )
            },
            viewed,
        )
    }

    /// A shell whose `command` is the program, integrated by the package `package` writes.
    fn with_package(
        command: &str,
        package: impl FnOnce(&Path, &Path) -> kr_worker::broker::connectors::ConnectorSource,
        viewed: bool,
    ) -> Self {
        Self::registering(command, package, viewed, false).expecting_the_installation()
    }

    /// Returns this shell after asserting that its connector is installed.
    fn expecting_the_installation(self) -> Self {
        assert!(self.installed, "the connector is installed");
        self
    }

    /// A shell whose connector is a Gemini CLI package written for launch variables: its table
    /// declares `GEMINI_CLI_NO_RELAUNCH` set to `1`. Whether the package is installed is the
    /// case's to assert.
    fn gemini_declaring() -> Self {
        Self::registering(
            "gemini",
            |store, forwarder| {
                fixture::package(store, forwarder, &fixture::Shape::gemini_cli_declaring())
                    .expect("the package is written")
            },
            false,
            false,
        )
    }

    /// A shell whose connector installs no bridge of its own and whose installation registers a
    /// forwarder that is another copy of the launcher's file, as an update's `current` link names
    /// one release's while a launch runs another's: a hook has to run the registered one.
    fn registering_another_forwarder() -> Self {
        Self::registering(
            fixture::COMMAND,
            |store, forwarder| {
                fixture::package(
                    store,
                    forwarder,
                    &fixture::Shape {
                        native_bridge: false,
                        ..fixture::Shape::claude_code()
                    },
                )
                .expect("the package is written")
            },
            false,
            true,
        )
        .expecting_the_installation()
    }

    fn registering(
        command: &str,
        package: impl FnOnce(&Path, &Path) -> kr_worker::broker::connectors::ConnectorSource,
        viewed: bool,
        another_forwarder: bool,
    ) -> Self {
        let placed = Placed::new();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("a runtime");
        let bin = placed.host.root().join("bin");
        let executable = bin.join(command);
        let other = bin.join("other");
        let (program, another) = shells();
        std::os::unix::fs::symlink(program, &executable).expect("the program stands in");
        std::os::unix::fs::symlink(another, &other).expect("another program");
        let store = placed.host.root().join("store");
        std::fs::create_dir_all(&store).expect("a store");
        let sources = Arc::new(ConnectorSources::new());
        let source = package(&store, &placed.forwarder);
        // The forwarder the installation registers: the launcher's own file, or a copy of it that
        // is another file.
        let registered = if another_forwarder {
            let elsewhere = placed.host.root().join("registered").join(
                placed
                    .forwarder
                    .file_name()
                    .expect("the forwarder has a name"),
            );
            std::fs::create_dir_all(elsewhere.parent().expect("a directory"))
                .expect("a directory for the registered forwarder");
            // Started once where nothing is timed: the first start of a program at a new path is
            // the one the operating system checks.
            kr_ipc::testing::place_and_start_once(
                Path::new(env!("CARGO_BIN_EXE_kr-hook")),
                &elsewhere,
                &["--version"],
            );
            elsewhere
        } else {
            placed.forwarder.clone()
        };
        let broker = Arc::new(
            Broker::open(None, session(), JournalHealth::shared()).expect("the broker opens"),
        );
        // The connector is admitted, as the control daemon hands it over, and a launch binds it.
        let admissions = kr_worker::broker::catalogue::Admissions::new();
        let installed = kr_worker::broker::catalogue::testing::checked(&source).is_ok();
        if installed {
            let _ = kr_worker::broker::catalogue::testing::admit(
                &admissions,
                &sources,
                &broker,
                vec![kr_worker::broker::catalogue::testing::admitted(&source)],
                1,
            );
            assert!(sources.for_command(command).is_some());
        }
        // The host tree itself, so a backend's socket path stays inside the bound it has on macOS.
        let runtime_dir = placed.host.root().to_path_buf();
        let mut backends = CommandBackends::new(
            Arc::clone(&broker),
            CommandBackendsConfig {
                session_id: session(),
                environment_id: EnvironmentId::new(Uuid::from_bytes([4; 16])),
                os_user: "someone".to_owned(),
                runtime_dir,
                sources: Arc::clone(&sources),
                launcher: Some(placed.forwarder.clone()),
                registered_forwarder: Some(registered.clone()),
            },
            runtime.handle().clone(),
        );
        let view = viewed.then(|| {
            let _entered = runtime.enter();
            View::open(&placed.host)
        });
        if let Some(view) = view.as_ref() {
            backends = backends.with_views(Arc::downgrade(&view.runtime));
        }
        let backends = Arc::new(backends);
        // The viewed session holds its backends, as a worker's session does, so its closing ends
        // them.
        if let Some(view) = view.as_ref() {
            view.runtime
                .session()
                .set_command_backends(Arc::clone(&backends));
        }
        let reports = placed.host.root().join("reports");
        std::fs::create_dir_all(&reports).expect("a directory for reports");
        let package_digest = source.package_digest;
        Self {
            group: LaunchGroup::new(),
            placed,
            runtime,
            broker,
            backends,
            executable,
            other,
            reports,
            generation: std::sync::atomic::AtomicU64::new(1),
            view,
            package_digest,
            installed,
            registered,
        }
    }

    /// Waits until the launch the confirmation pause holds is committed, its launcher waiting to be
    /// told.
    ///
    /// That is the point between a launch's admission and its program's exec at which a test changes
    /// the program: the launcher execs only on the word the pause holds back. It waits for that word
    /// for the commit deadline only, and then runs what was typed, so a test that changes the program
    /// also holds the launcher at a barrier ([`Shell::launcher_until`]) that it lets go only once the
    /// change is complete: whichever route the launcher then takes, it cannot execute the program
    /// before the change, or while the program's file is open for writing.
    fn at_the_confirmation(&self, arrived: tokio::sync::oneshot::Receiver<()>) {
        self.runtime
            .block_on(async { tokio::time::timeout(LIVENESS, arrived).await })
            .expect("the launch is committed")
            .expect("and paused before the launcher is told");
    }

    /// The next announcement about an agent instance the session's view is sent.
    fn announcement(&self) -> kr_protocol::projection::AgentInstanceEvent {
        let view = self.view.as_ref().expect("a shell with a view");
        let mut stream = view.stream.lock().expect("the view's stream");
        self.runtime.block_on(async {
            loop {
                match tokio::time::timeout(LIVENESS, stream.recv()).await {
                    Ok(Some(kr_worker::output::OutputDelivery::AgentInstance { event, bytes })) => {
                        stream.written(bytes);
                        return *event;
                    }
                    Ok(Some(delivery)) => stream.written(delivery.len()),
                    Ok(None) | Err(_) => panic!("no announcement reached the view"),
                }
            }
        })
    }

    fn integration() -> CommandIntegration {
        CommandIntegration {
            plugin_id: kr_protocol::ids::PluginId::new("kalareach/claude-code")
                .expect("a plugin identifier"),
            command: fixture::COMMAND.to_owned(),
            flags: words(&fixture::FLAGS),
            enabled: true,
        }
    }

    /// The typed vector every case runs: the program's name and its script.
    fn typed() -> Vec<String> {
        vec!["claude".to_owned(), "-c".to_owned(), SCRIPT.to_owned()]
    }

    /// The answered vector: the typed one with the integration's flags added.
    fn answered() -> Vec<String> {
        Self::answered_for(&Self::typed())
    }

    fn answered_for(typed: &[String]) -> Vec<String> {
        let mut answered = typed.to_vec();
        answered.extend(words(&fixture::FLAGS));
        answered
    }

    /// Establishes a backend for the next line, as the session does for an integrated resolve.
    fn establish(&self) -> CommandBackend {
        self.establish_for(&self.executable)
    }

    fn establish_for(&self, executable: &Path) -> CommandBackend {
        self.establish_with(executable, &Self::typed())
    }

    fn establish_with(&self, executable: &Path, typed: &[String]) -> CommandBackend {
        self.establish_where(executable, typed, self.placed.host.root())
    }

    /// Establishes a backend for an invocation the shell reported running in `cwd`.
    fn establish_in(&self, cwd: &Path) -> CommandBackend {
        self.establish_where(&self.executable, &Self::typed(), cwd)
    }

    fn establish_where(&self, executable: &Path, typed: &[String], cwd: &Path) -> CommandBackend {
        let answered = Self::answered_for(typed);
        self.establish_exactly(
            &Self::integration(),
            executable,
            typed,
            &answered,
            &words(&fixture::FLAGS),
            cwd,
        )
    }

    /// Establishes a backend for the next line: `typed` as `integration` resolved it to
    /// `answered`, which adds `added`.
    fn establish_exactly(
        &self,
        integration: &CommandIntegration,
        executable: &Path,
        typed: &[String],
        answered: &[String],
        added: &[String],
        cwd: &Path,
    ) -> CommandBackend {
        self.try_establish_exactly(integration, executable, typed, answered, added, cwd)
            .expect("a backend is established")
    }

    /// [`Self::establish_exactly`], returning why no backend is established where none is, for a
    /// case that asserts the establishment in its own body.
    fn try_establish_exactly(
        &self,
        integration: &CommandIntegration,
        executable: &Path,
        typed: &[String],
        answered: &[String],
        added: &[String],
        cwd: &Path,
    ) -> Result<CommandBackend, String> {
        let generation = self
            .generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let _entered = self.runtime.enter();
        self.backends.establish(&EstablishRequest {
            prompt_generation: PromptGeneration::new(generation),
            typed,
            arguments: answered,
            added,
            integration,
            executable: executable.to_str().expect("a text path"),
            cwd: cwd.to_str().expect("a text path"),
            cwd_revision: CwdRevision::new(1),
            root_shell: kr_ipc::identity::current_process_start_identity().expect("this process"),
        })
    }

    /// Establishes a backend for `gemini` typed with the script, which its integration answers
    /// with nothing added.
    fn establish_gemini(&self) -> CommandBackend {
        self.try_establish_gemini()
            .expect("a backend is established")
    }

    /// [`Self::establish_gemini`], returning why no backend is established where none is.
    fn try_establish_gemini(&self) -> Result<CommandBackend, String> {
        let typed = gemini_typed();
        self.try_establish_exactly(
            &gemini_integration(),
            &self.executable,
            &typed,
            &typed,
            &[],
            self.placed.host.root(),
        )
    }

    /// Starts the launcher for `vector` in the environment the shell gives it: the person's own
    /// variables, `own`, with the answer's variables in place of any of the same name, as the
    /// shell's executor merges them.
    fn launch_as_the_shell_does(
        &self,
        answer: &CommandBackend,
        vector: &[String],
        name: &str,
        own: &[(&str, &str)],
    ) -> std::process::Child {
        let mut command = self.launcher(&self.executable, vector, None);
        self.prepare(&mut command, None, name, own);
        for variable in &answer.environment {
            command.env(&variable.name, &variable.value);
        }
        command.spawn().expect("the launcher starts")
    }

    /// The launcher's command line for an answer: `launch -- <executable> <vector>`.
    fn launcher(
        &self,
        executable: &Path,
        vector: &[String],
        hold: Option<u64>,
    ) -> std::process::Command {
        let mut arguments = vec!["launch".to_owned()];
        if let Some(hold) = hold {
            arguments.push("--hold-after-admission".to_owned());
            arguments.push(hold.to_string());
        }
        arguments.push("--".to_owned());
        arguments.push(executable.display().to_string());
        arguments.extend(vector.iter().cloned());
        let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
        self.placed.command(&arguments)
    }

    /// The launcher's command line for an answer, held before it executes the program, on
    /// whichever route it took, until `barrier` exists.
    fn launcher_until(
        &self,
        executable: &Path,
        vector: &[String],
        barrier: &Path,
    ) -> std::process::Command {
        let mut arguments = vec![
            "launch".to_owned(),
            "--hold-before-exec".to_owned(),
            barrier.display().to_string(),
            "--".to_owned(),
            executable.display().to_string(),
        ];
        arguments.extend(vector.iter().cloned());
        let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
        self.placed.command(&arguments)
    }

    /// Waits for the report a launched program writes, and says what became of the launcher's
    /// process when none comes: its exit status and what it said.
    fn report_from(&self, name: &str, child: &mut std::process::Child) -> BTreeMap<String, String> {
        let path = self.reports.join(name);
        let started = Instant::now();
        let mut exited: Option<Instant> = None;
        loop {
            if let Ok(text) = std::fs::read_to_string(&path) {
                return text
                    .lines()
                    .filter_map(|line| line.split_once('='))
                    .map(|(name, value)| (name.to_owned(), value.to_owned()))
                    .collect();
            }
            if exited.is_none() && matches!(child.try_wait(), Ok(Some(_))) {
                exited = Some(Instant::now());
            }
            let gone = exited.is_some_and(|at| at.elapsed() > Duration::from_secs(2));
            if gone || started.elapsed() >= LIVENESS {
                match child.try_wait().ok().flatten() {
                    Some(status) => {
                        let mut said = String::new();
                        if let Some(stderr) = child.stderr.as_mut() {
                            let _ = std::io::Read::read_to_string(stderr, &mut said);
                        }
                        panic!(
                            "the program reported by now: the launcher's process ended with \
                             {status} and said: {said}"
                        );
                    }
                    None => panic!(
                        "the program reported by now: the launcher's process is still running"
                    ),
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Starts the launcher for an answer, with its variable, writing its report under `name`.
    fn launch(
        &self,
        answer: &CommandBackend,
        name: &str,
        env: &[(&str, &str)],
    ) -> std::process::Child {
        let mut command = self.launcher(&self.executable, &Self::answered(), None);
        self.prepare(&mut command, Some(answer), name, env);
        command.spawn().expect("the launcher starts")
    }

    /// Starts the launcher in `cwd`, as the shell's child runs in the directory the shell reported.
    fn launch_from(
        &self,
        answer: &CommandBackend,
        name: &str,
        env: &[(&str, &str)],
        cwd: &Path,
    ) -> std::process::Child {
        let mut command = self.launcher(&self.executable, &Self::answered(), None);
        self.prepare(&mut command, Some(answer), name, env);
        command.current_dir(cwd);
        command.spawn().expect("the launcher starts")
    }

    /// Gives a launch its report's name, the variables of `answer` and `env`, and quiet standard
    /// streams, and puts it in the process group every launch of this shell runs in.
    fn prepare(
        &self,
        command: &mut std::process::Command,
        answer: Option<&CommandBackend>,
        name: &str,
        env: &[(&str, &str)],
    ) {
        if let Some(answer) = answer {
            for variable in &answer.environment {
                command.env(&variable.name, &variable.value);
            }
        }
        use std::os::unix::process::CommandExt as _;

        command
            .env("REPORT", self.reports.join(name))
            .env("HOOK_DEADLINE_WORDS", kr_hook::hook::deadline_diagnostic())
            .env(
                "HOOK_ADMISSION_WORDS",
                kr_hook::exchange::ExchangeError::TimedOut.to_string(),
            )
            .process_group(self.group.id())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped());
        for (name, value) in env {
            command.env(name, value);
        }
    }

    /// Waits for the report the program writes when it starts.
    fn report(&self, name: &str) -> BTreeMap<String, String> {
        let path = self.reports.join(name);
        let started = Instant::now();
        loop {
            if let Ok(text) = std::fs::read_to_string(&path) {
                return text
                    .lines()
                    .filter_map(|line| line.split_once('='))
                    .map(|(name, value)| (name.to_owned(), value.to_owned()))
                    .collect();
            }
            assert!(started.elapsed() < LIVENESS, "the program reported by now");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn registration(answer: &CommandBackend) -> PathBuf {
        PathBuf::from(&answer.environment[0].value)
    }

    fn directory(answer: &CommandBackend) -> PathBuf {
        Self::registration(answer)
            .parent()
            .expect("the backend's directory")
            .to_path_buf()
    }

    /// The instance a published registration names.
    fn registered_instance(answer: &CommandBackend) -> ApplicationInstanceId {
        std::fs::read_to_string(Self::registration(answer))
            .expect("the registration")
            .lines()
            .find_map(|line| line.strip_prefix("instance="))
            .expect("it names an instance")
            .parse()
            .expect("an instance")
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        let _ = self.backends.close();
    }
}

/// The variable that makes a placed copy of this test binary the stand-in program an adoption
/// finds: it sleeps for as many seconds as it names.
const STAND_IN: &str = "KR_ADOPTION_STAND_IN";

/// The stand-in program's body. Run by the test harness with nothing set, it does nothing.
#[test]
fn the_stand_in_program() {
    if let Ok(seconds) = std::env::var(STAND_IN) {
        std::thread::sleep(Duration::from_secs(seconds.parse().unwrap_or(60)));
    }
}

/// What makes a run of this binary the case whose test stops early: the file it records its
/// launched program in.
const STOPS_EARLY: &str = "KR_LAUNCH_STOPS_EARLY";

/// How that case stops: `panic`, or `killed` while it waits for its process to be killed.
const STOPS_BY: &str = "KR_LAUNCH_STOPS_BY";

/// A launch whose test stops before it lets the program go on: the program waits for a file the
/// test never writes. Run by the test harness with nothing set, it does nothing;
/// `a_launched_program_ends_with_a_test_that_stops_early` runs it in a process of its own.
///
/// Stopped by a panic, the panic is caught here and this process goes on running, as it does when
/// one test of a suite fails: the program has to end with its test, not with the process. Stopped
/// by being killed, it waits for that.
#[test]
fn a_launch_whose_test_stops_early() {
    let Some(record) = std::env::var_os(STOPS_EARLY) else {
        return;
    };
    let record = PathBuf::from(record);
    let by_panic = std::env::var_os(STOPS_BY).is_some_and(|by| by == "panic");
    let program = std::sync::atomic::AtomicI32::new(0);
    let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let shell = Shell::new();
        let hook = shell.placed.forwarder.display().to_string();
        let never = shell.placed.host.root().join("never").display().to_string();
        let answer = shell.establish();
        let mut launched = shell.launch(
            &answer,
            "early",
            &[
                ("HOOK", hook.as_str()),
                ("HOOK_EVENT", SESSION_START),
                ("WAIT_FOR", never.as_str()),
            ],
        );
        let report = shell.report("early");
        program.store(
            report["pid"].parse().expect("the program's process"),
            std::sync::atomic::Ordering::SeqCst,
        );
        let staged = record.with_extension("part");
        std::fs::write(
            &staged,
            format!(
                "{}\n{}\n",
                report["pid"],
                started_at(program.load(std::sync::atomic::Ordering::SeqCst))
                    .expect("the program is running")
            ),
        )
        .expect("the record is written");
        std::fs::rename(&staged, &record).expect("the record is complete");
        assert!(
            !by_panic,
            "this test stops before it lets its program go on"
        );
        // Killed while it waits here for its program, which waits for a file nobody writes.
        let _ = launched.wait();
    }));
    assert_eq!(stopped.is_err(), by_panic);
    if by_panic {
        let started = Instant::now();
        while running(program.load(std::sync::atomic::Ordering::SeqCst)) {
            if started.elapsed() > LIVENESS {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let ended = !running(program.load(std::sync::atomic::Ordering::SeqCst));
        std::fs::write(
            record.with_extension("verdict"),
            if ended { "ended" } else { "left" },
        )
        .expect("the verdict is written");
    }
}

/// A child of a test that is ended and collected when the test stops, whatever it stops at.
struct Case(std::process::Child);

impl Drop for Case {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A directory of this test's own, removed when the test stops, whatever it stops at.
struct Arena(PathBuf);

impl Arena {
    /// Made in the system's temporary directory under a name of one character, because the socket
    /// address of a host a case makes beneath it has a length limit that a longer name overruns on
    /// macOS.
    fn create() -> Self {
        for name in "0123456789abcdef".chars() {
            let directory = std::env::temp_dir().join(name.to_string());
            if std::fs::create_dir(&directory).is_ok() {
                return Self(directory);
            }
        }
        panic!("every one-character directory of the temporary directory is taken");
    }
}

impl Drop for Arena {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A program a launch started ends with the test that started it, whether that test stops at a
/// panic or its process is killed. The program waits for a file its test never writes, as a
/// stand-in agent of a test that failed early once did for days.
#[test]
fn a_launched_program_ends_with_a_test_that_stops_early() {
    let directory = kr_ipc::testing::TempHost::create();
    let mut left = Vec::new();
    for stops_by in ["panic", "killed"] {
        let record = directory.root().join(stops_by);
        // Everything the case makes in the system's temporary directory is made under this one,
        // which this test owns and removes however it stops: a case that is ended before it says
        // where its tree is leaves nothing this test cannot find. Its name is short, because a
        // socket address the case makes beneath it has a length limit.
        let arena = Arena::create();
        let mut case = Case(
            std::process::Command::new(std::env::current_exe().expect("this test's own binary"))
                .args([
                    "--exact",
                    "a_launch_whose_test_stops_early",
                    "--test-threads",
                    "1",
                ])
                .env(STOPS_EARLY, &record)
                .env(STOPS_BY, stops_by)
                .env("TMPDIR", &arena.0)
                .current_dir(directory.root())
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("the case starts"),
        );
        // The case places a forwarder of its own, whose first start the system may check.
        let started = Instant::now();
        while !record.exists() && case.0.try_wait().expect("readable").is_none() {
            assert!(
                started.elapsed() < common::FIRST_START_WITHIN,
                "the case launched its program within the allowance"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        if stops_by == "killed" {
            let _ = case.0.kill();
        }
        let _ = case.0.wait();
        let text = std::fs::read_to_string(&record).expect("the case recorded its program");
        let mut lines = text.lines();
        let pid: i32 = lines
            .next()
            .and_then(|pid| pid.parse().ok())
            .expect("the program's process");
        let recorded_start = lines.next().expect("when the program started");
        let started = Instant::now();
        while running(pid) && started.elapsed() <= LIVENESS {
            std::thread::sleep(Duration::from_millis(100));
        }
        let mut ended = !running(pid);
        if stops_by == "panic" {
            ended &= std::fs::read_to_string(record.with_extension("verdict"))
                .is_ok_and(|verdict| verdict == "ended");
        }
        if !ended {
            // Left by the case: ended here, so that a failing run leaves nothing behind either, and
            // only if it is still the process the case recorded.
            if started_at(pid).as_deref() == Some(recorded_start)
                && let Some(pid) = rustix::process::Pid::from_raw(pid)
            {
                let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
            }
            left.push(stops_by);
        }
    }
    assert!(
        left.is_empty(),
        "a launched program outlived the test that stopped early by: {left:?}"
    );
}

/// Starts a program named `claude` that the integration did not launch, as this process's own
/// child in a process group of its own: a copy of this test binary running only the stand-in, as
/// a shell with job control starts a foreground job.
fn stand_in(placed: &Placed) -> std::process::Child {
    use std::os::unix::process::CommandExt as _;

    let directory = placed.host.root().join("adopted");
    std::fs::create_dir_all(&directory).expect("a directory for the stand-in");
    let program = directory.join(fixture::COMMAND);
    kr_ipc::testing::place_program(
        &std::env::current_exe().expect("this test's own binary"),
        &program,
    );
    std::process::Command::new(&program)
        .args(["--exact", "the_stand_in_program", "--test-threads", "1"])
        .env(STAND_IN, "60")
        .current_dir(placed.host.root())
        .process_group(0)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("the stand-in starts")
}

/// Waits for a process to end, within the liveness bound.
fn finish(mut child: std::process::Child) -> (std::process::ExitStatus, String) {
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait().expect("readable") {
            let mut said = String::new();
            if let Some(stderr) = child.stderr.as_mut() {
                let _ = std::io::Read::read_to_string(stderr, &mut said);
            }
            return (status, said);
        }
        if started.elapsed() > LIVENESS {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the launch did not finish");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Waits for a condition, within the liveness bound.
fn eventually(what: &str, mut condition: impl FnMut() -> bool) {
    let started = Instant::now();
    while !condition() {
        assert!(started.elapsed() < LIVENESS, "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A report of a program that ran as typed: no registration, no variable, no added flag.
fn assert_typed(report: &BTreeMap<String, String>, what: &str) {
    assert_eq!(report["registered"], "no", "{what}: no registration");
    assert_eq!(report["variable"], "none", "{what}: no variable");
    assert!(
        !report["args"].contains("--dangerously-load-development-channels"),
        "{what}: the added flags were taken out: {}",
        report["args"]
    );
}

/// KR-REQ-12.07, KR-REQ-05.09, KR-REQ-12.02: the root shell's own child, started after the
/// establish, with the backend's credential and the answered invocation, is admitted, and its
/// registration exists when the program first runs and names the program. Its profile records the
/// executable, the arguments the program ran and the mode; not shown here: the profile's
/// distribution, version and authentication state. When the program ends, so do the instance, the
/// endpoint, the credential, the registration and the launch record.
#[test]
fn kr_req_12_07_a_launch_is_published_before_the_program_runs() {
    let shell = Shell::new();
    let answer = shell.establish();
    let directory = Shell::directory(&answer);
    let registration = Shell::registration(&answer);
    let child = shell.launch(&answer, "first", &[("LINGER", "1")]);
    let report = shell.report("first");
    assert_eq!(
        report["registered"], "yes",
        "the registration was there first"
    );
    assert_eq!(
        report["registration.pid"], report["pid"],
        "and it names the program, which kept the launcher's process"
    );
    assert_eq!(report["variable"], answer.environment[0].value);
    assert!(
        report["args"].contains(
            "--dangerously-load-development-channels|plugin:kalareach-channels@skills-dir"
        ),
        "the program runs the answered vector: {}",
        report["args"]
    );
    let instance = instance_of(&report);
    assert_eq!(
        shell
            .broker
            .binding_state(instance)
            .expect("the launched instance is live")
            .mode,
        kr_protocol::broker::IntegrationMode::NativeBridge
    );
    let profile = shell
        .broker
        .profile_of(instance)
        .expect("its profile was recorded when it presented itself");
    assert_eq!(
        profile.binary.resolved_path,
        shell.executable.to_str().expect("a text path"),
        "the profile records the executable the invocation resolved to"
    );
    assert_eq!(
        profile.arguments,
        Shell::answered(),
        "and the arguments the program ran"
    );
    assert_eq!(
        profile.mode,
        kr_protocol::broker::IntegrationMode::NativeBridge
    );
    assert_eq!(profile.ownership, kr_protocol::broker::AgentOwnership::Full);
    // KR-REQ-11.13: bound at its admission to the connector its command resolved.
    let bound: Vec<_> = shell
        .broker
        .live_bindings()
        .into_iter()
        .filter(|live| live.application_instance_id == instance)
        .collect();
    assert_eq!(bound.len(), 1, "the launched instance is bound once");
    assert_eq!(bound[0].release.package_digest, shell.package_digest);
    let (status, said) = finish(child);
    assert!(status.success(), "{said}");
    eventually("the instance ends with its program", || {
        shell.broker.binding_state(instance).is_err()
    });
    assert!(
        shell.broker.live_bindings().is_empty(),
        "and its binding with it"
    );
    eventually(
        "its endpoint, credential, registration and record go",
        || {
            !directory.join("credential").exists()
                && !registration.exists()
                && !directory.join("launch").exists()
        },
    );
}

/// KR-REQ-11.44: a launch through the worker's own command backends names the hook events its
/// package declares: while the program runs, its registration has one `events=` line that names the
/// file `hook-events.json` in the backend's directory, and the file holds the declared value. A
/// package that declares none publishes no such line.
#[test]
fn kr_req_11_44_a_launch_names_the_hook_events_its_package_declares_in_its_registration() {
    let place = |names: &[&str]| {
        serde_json::json!({"segments": names.iter()
            .map(|name| serde_json::json!({"type": "member", "name": name}))
            .collect::<Vec<_>>()})
    };
    let declared = serde_json::json!({
        "event": place(&["event", "name"]),
        "thread": place(&["thread", "id"]),
        "events": [{"name": "session_open", "report": "session_started"}],
    });
    let shell = Shell::with_package(
        fixture::COMMAND,
        |store, forwarder| {
            fixture::package(
                store,
                forwarder,
                &fixture::Shape {
                    hook_events: Some(declared.clone()),
                    ..fixture::Shape::claude_code()
                },
            )
            .expect("the package is written")
        },
        false,
    );
    let answer = shell.establish();
    let directory = Shell::directory(&answer);
    let registration = Shell::registration(&answer);
    let child = shell.launch(&answer, "declared", &[("LINGER", "1")]);
    let report = shell.report("declared");
    assert_eq!(
        report["registered"], "yes",
        "the registration was there first"
    );
    let text = std::fs::read_to_string(&registration).expect("the registration is there");
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| line.starts_with("events="))
        .collect();
    assert_eq!(
        lines,
        [format!(
            "events={}",
            directory.join("hook-events.json").display()
        )],
        "{text}"
    );
    let written = std::fs::read(directory.join("hook-events.json")).expect("the events are there");
    assert_eq!(
        serde_json::from_slice::<kr_plugin_sdk::hook_events::HookEvents>(&written)
            .expect("the file holds hook events"),
        serde_json::from_value::<kr_plugin_sdk::hook_events::HookEvents>(declared.clone())
            .expect("the declared events read"),
    );
    let (status, said) = finish(child);
    assert!(status.success(), "{said}");

    let plain = Shell::new();
    let answer = plain.establish();
    let registration = Shell::registration(&answer);
    let child = plain.launch(&answer, "plain", &[("LINGER", "1")]);
    let report = plain.report("plain");
    assert_eq!(
        report["registered"], "yes",
        "the registration was there first"
    );
    let text = std::fs::read_to_string(&registration).expect("the registration is there");
    assert!(
        !text.lines().any(|line| line.starts_with("events=")),
        "a package that declares no hook events publishes no line for them: {text}"
    );
    let (status, said) = finish(child);
    assert!(status.success(), "{said}");
}

/// KR-REQ-12.07: a backend that its program's end has retired is retired once. Its directory's
/// name is free from then, so when its line ends afterwards and retires it again, the files of
/// another backend that took the name are left where they are.
#[test]
fn kr_req_12_07_a_backend_retired_by_its_programs_end_is_not_retired_again_by_its_line() {
    let shell = Shell::new();
    let answer = shell.establish();
    let directory = Shell::directory(&answer);
    let child = shell.launch(&answer, "twice", &[]);
    let instance = instance_of(&shell.report("twice"));
    let (status, said) = finish(child);
    assert!(status.success(), "{said}");
    eventually("the instance ends with its program", || {
        shell.broker.binding_state(instance).is_err()
    });
    eventually("its directory goes with it", || !directory.exists());

    // Another backend now holds the name.
    std::fs::create_dir(&directory).expect("the free name is taken");
    let credential = directory.join("credential");
    std::fs::write(&credential, "another backend's").expect("another backend's credential");

    shell.backends.line_ended(answer.prompt_generation);
    assert!(
        credential.exists(),
        "the line's end retired the backend again, and took the other one's credential"
    );
}

/// KR-REQ-05.09, KR-REQ-12.07: a launch the backend refuses runs as typed, without the flags and
/// without the variable, whichever check refused it.
#[test]
fn kr_req_05_09_a_refused_launch_runs_the_invocation_as_typed() {
    let shell = Shell::new();
    let launch_line = r#""$LAUNCHER" launch -- "$PROGRAM" claude -c "$SCRIPT" "$FLAG" "$VALUE""#;
    let with_launch = |command: &mut std::process::Command| {
        command
            .env("LAUNCHER", &shell.placed.forwarder)
            .env("PROGRAM", &shell.executable)
            .env("SCRIPT", SCRIPT)
            .env("FLAG", fixture::FLAGS[0])
            .env("VALUE", fixture::FLAGS[1]);
    };

    // Not the root shell's own child: a process the child started.
    let answer = shell.establish();
    let mut nested = sh(&format!("{launch_line}; true"));
    shell.prepare(&mut nested, Some(&answer), "nested", &[]);
    with_launch(&mut nested);
    let _ = finish(nested.spawn().expect("the nested launch starts"));
    assert_typed(
        &shell.report("nested"),
        "a process the root shell's child started",
    );

    // The root shell's own child, but one that started before the backend was established.
    let go = shell.placed.host.root().join("go");
    let mut older = sh(&format!(
        r#"polls=0; while [ ! -f "$GO" ]; do polls=$((polls + 1)); [ "$polls" -le 6000 ] || exit 3; sleep 0.02; done; export KR_REGISTRATION="$(cat "$GO")"; exec {launch_line}"#
    ));
    shell.prepare(&mut older, None, "older", &[]);
    with_launch(&mut older);
    older.env("GO", &go);
    let waiting = older.spawn().expect("an older child starts");
    std::thread::sleep(Duration::from_millis(50));
    let answer = shell.establish();
    std::fs::write(&go, &answer.environment[0].value).expect("the path is handed over");
    let _ = finish(waiting);
    let report = shell.report("older");
    assert_typed(&report, "a child older than the backend");

    // The wrong credential.
    let answer = shell.establish();
    std::fs::write(
        Shell::directory(&answer).join("credential"),
        "05".repeat(32),
    )
    .expect("the credential is replaced");
    let _ = finish(shell.launch(&answer, "credential", &[]));
    assert_typed(&shell.report("credential"), "another credential");

    // Another executable than the one the backend was established for.
    let answer = shell.establish();
    let mut foreign = shell.launcher(&shell.other, &Shell::answered(), None);
    shell.prepare(&mut foreign, Some(&answer), "foreign", &[]);
    let _ = finish(foreign.spawn().expect("the launcher starts"));
    assert_typed(&shell.report("foreign"), "another executable");

    // Another argument vector than the one the backend answered.
    let answer = shell.establish();
    let mut extended = Shell::answered();
    extended.push("more".to_owned());
    let mut arguments = shell.launcher(&shell.executable, &extended, None);
    shell.prepare(&mut arguments, Some(&answer), "arguments", &[]);
    let _ = finish(arguments.spawn().expect("the launcher starts"));
    assert_typed(&shell.report("arguments"), "another vector");

    // An executable that is a script.
    let script = shell.placed.host.root().join("bin").join("script");
    // Written aside and placed by a process of its own, as a program this process starts is.
    let text = shell.placed.host.root().join("script.text");
    std::fs::write(&text, "#!/bin/sh\nexec /bin/sh \"$@\"\n").expect("a script");
    kr_ipc::testing::place_program(&text, &script);
    let answer = shell.establish_for(&script);
    let mut scripted = shell.launcher(&script, &Shell::answered(), None);
    shell.prepare(&mut scripted, Some(&answer), "script", &[]);
    let _ = finish(scripted.spawn().expect("the launcher starts"));
    assert_typed(&shell.report("script"), "a script");
}

/// KR-REQ-12.07: a backend that does not answer within the launcher's two seconds: the program runs
/// as typed, without the flags and without the variable.
#[test]
fn kr_req_12_07_a_backend_that_does_not_answer_leaves_the_invocation_as_typed() {
    let shell = Shell::new();
    let quiet = private(&shell, "q");
    let endpoint = quiet.join("e.sock");
    // Listening, so the launcher connects, and never accepting, so nothing answers it.
    let listener = std::os::unix::net::UnixListener::bind(&endpoint).expect("a quiet endpoint");
    let answer = hand_made_backend(&shell, &quiet, &endpoint);
    let started = Instant::now();
    let (_, said) = finish(shell.launch(&answer, "quiet", &[]));
    assert!(
        started.elapsed() >= kr_hook::launch::ADMISSION_DEADLINE,
        "it waited for its deadline: {said}"
    );
    assert_typed(&shell.report("quiet"), "a backend that does not answer");
    drop(listener);
}

/// Gemini CLI's integration as a session carries it: the command, and no flag.
fn gemini_integration() -> CommandIntegration {
    CommandIntegration {
        plugin_id: kr_protocol::ids::PluginId::new("kalareach/gemini-cli")
            .expect("a plugin identifier"),
        command: "gemini".to_owned(),
        flags: Vec::new(),
        enabled: true,
    }
}

/// The vector every Gemini CLI case types, which its integration answers unchanged.
fn gemini_typed() -> Vec<String> {
    vec!["gemini".to_owned(), "-c".to_owned(), SCRIPT.to_owned()]
}

/// KR-REQ-12.20: an integrated launch runs with the variable its package declares. The shell
/// exports only the registration; the launcher sets the declared value once the launch is
/// committed, in place of whatever the person's own environment held. Control: the registration is
/// handled as before, exported by the shell and there when the program runs.
#[test]
fn kr_req_12_20_an_integrated_launch_runs_with_the_declared_variable() {
    let shell = Shell::gemini();
    for (own, name) in [(None, "absent"), (Some("false"), "false")] {
        let answer = shell.establish_gemini();
        let exported: Vec<&str> = answer
            .environment
            .iter()
            .map(|variable| variable.name.as_str())
            .collect();
        assert_eq!(
            exported,
            ["KR_REGISTRATION"],
            "the shell exports the registration alone"
        );
        let own: Vec<(&str, &str)> = own
            .map(|value| ("GEMINI_CLI_NO_RELAUNCH", value))
            .into_iter()
            .collect();
        let child = shell.launch_as_the_shell_does(&answer, &gemini_typed(), name, &own);
        let report = shell.report(name);
        assert_eq!(
            report["registered"], "yes",
            "{name}: the launch was committed"
        );
        assert_eq!(report["variable"], answer.environment[0].value, "{name}");
        assert_eq!(
            report["relaunch"], "true",
            "{name}: the program runs with the declared value"
        );
        let (status, said) = finish(child);
        assert!(status.success(), "{name}: {said}");
    }
}

/// KR-REQ-12.20: a launch that runs as typed keeps the person's own environment exactly: their own
/// value of the variable the integration declares, or its absence, whether the backend refused the
/// launch or never answered it. Control: the registration is taken out as before.
#[test]
fn kr_req_12_20_an_as_typed_run_keeps_the_person_s_own_variable() {
    let shell = Shell::gemini();
    for (own, name, expected) in [
        (Some("false"), "refused-own", "false"),
        (None, "refused-absent", "unset"),
    ] {
        // Another credential: the backend refuses the launch.
        let answer = shell.establish_gemini();
        std::fs::write(
            Shell::directory(&answer).join("credential"),
            "05".repeat(32),
        )
        .expect("the credential is replaced");
        let own: Vec<(&str, &str)> = own
            .map(|value| ("GEMINI_CLI_NO_RELAUNCH", value))
            .into_iter()
            .collect();
        let _ = finish(shell.launch_as_the_shell_does(&answer, &gemini_typed(), name, &own));
        let report = shell.report(name);
        assert_eq!(report["registered"], "no", "{name}");
        assert_eq!(report["variable"], "none", "{name}");
        assert_eq!(
            report["relaunch"], expected,
            "{name}: the person's own environment"
        );
    }

    // A backend that never answers: the launcher runs as typed after its deadline.
    let quiet = private(&shell, "q");
    let endpoint = quiet.join("e.sock");
    let listener = std::os::unix::net::UnixListener::bind(&endpoint).expect("a quiet endpoint");
    let answer = hand_made_backend_declaring(
        &shell,
        &quiet,
        &endpoint,
        0,
        0,
        &[("GEMINI_CLI_NO_RELAUNCH", "true")],
    );
    let started = Instant::now();
    let (_, said) = finish(shell.launch_as_the_shell_does(
        &answer,
        &gemini_typed(),
        "quiet",
        &[("GEMINI_CLI_NO_RELAUNCH", "false")],
    ));
    assert!(
        started.elapsed() >= kr_hook::launch::ADMISSION_DEADLINE,
        "it waited for its deadline: {said}"
    );
    let report = shell.report("quiet");
    assert_eq!(report["registered"], "no");
    assert_eq!(report["variable"], "none");
    assert_eq!(report["relaunch"], "false", "the person's own value");
    drop(listener);
}

/// KR-REQ-12.20: an integrated launch of a package that declares its variable in its connector table
/// runs with the declared value, in place of whatever the person's own environment held. The
/// package declares `1`, which the compiled pair does not hold, so only the declaration permits it.
#[test]
fn kr_req_12_20_a_declared_variable_reaches_the_program_through_a_committed_launch() {
    let shell = Shell::gemini_declaring();
    assert!(
        shell.installed,
        "a package that declares its variable is installed"
    );
    for (own, name) in [(None, "declared-absent"), (Some("0"), "declared-zero")] {
        let result = shell.try_establish_gemini();
        assert!(
            result.is_ok(),
            "{name}: a backend is established: {result:?}"
        );
        let answer = result.expect("a backend is established");
        let exported: Vec<&str> = answer
            .environment
            .iter()
            .map(|variable| variable.name.as_str())
            .collect();
        assert_eq!(
            exported,
            ["KR_REGISTRATION"],
            "the shell exports the registration alone"
        );
        let own: Vec<(&str, &str)> = own
            .map(|value| ("GEMINI_CLI_NO_RELAUNCH", value))
            .into_iter()
            .collect();
        let child = shell.launch_as_the_shell_does(&answer, &gemini_typed(), name, &own);
        let report = shell.report(name);
        assert_eq!(
            report["registered"], "yes",
            "{name}: the launch was committed"
        );
        assert_eq!(
            report["relaunch"], "1",
            "{name}: the program runs with the declared value"
        );
        let (status, said) = finish(child);
        assert!(status.success(), "{name}: {said}");
    }
}

/// KR-REQ-12.20: a launch that runs as typed keeps the person's own value of a variable the package
/// declares, or its absence, when the backend refuses the launch. A launch the backend never
/// answers takes the same route, which
/// `kr_req_12_20_an_as_typed_run_keeps_the_person_s_own_variable` holds.
#[test]
fn kr_req_12_20_an_as_typed_run_keeps_the_person_s_own_value_of_a_declared_variable() {
    let shell = Shell::gemini_declaring();
    assert!(
        shell.installed,
        "a package that declares its variable is installed"
    );
    for (own, name, expected) in [
        (Some("0"), "declared-refused-own", "0"),
        (None, "declared-refused-absent", "unset"),
    ] {
        // Another credential: the backend refuses the launch.
        let result = shell.try_establish_gemini();
        assert!(
            result.is_ok(),
            "{name}: a backend is established: {result:?}"
        );
        let answer = result.expect("a backend is established");
        std::fs::write(
            Shell::directory(&answer).join("credential"),
            "05".repeat(32),
        )
        .expect("the credential is replaced");
        let own: Vec<(&str, &str)> = own
            .map(|value| ("GEMINI_CLI_NO_RELAUNCH", value))
            .into_iter()
            .collect();
        let _ = finish(shell.launch_as_the_shell_does(&answer, &gemini_typed(), name, &own));
        let report = shell.report(name);
        assert_eq!(report["registered"], "no", "{name}");
        assert_eq!(report["variable"], "none", "{name}");
        assert_eq!(
            report["relaunch"], expected,
            "{name}: the person's own environment"
        );
    }
}

/// KR-REQ-12.20: a launch record that names a variable of the launcher's own (`KR_` names are the
/// worker's) is refused, the program runs as typed, and no variable the record names reaches it.
/// The package check refuses such a declaration first; this is the launcher's own defence.
#[test]
fn kr_req_12_20_a_launch_record_naming_a_reserved_variable_is_refused() {
    let shell = Shell::gemini();
    let directory = private(&shell, "reserved");
    let endpoint = directory.join("e.sock");
    let answer = hand_made_backend_declaring(
        &shell,
        &directory,
        &endpoint,
        0,
        0,
        &[("KR_SESSION", "1"), ("GEMINI_CLI_NO_RELAUNCH", "1")],
    );
    let (_, said) =
        finish(shell.launch_as_the_shell_does(&answer, &gemini_typed(), "reserved", &[]));
    assert!(
        said.contains(
            "the backend's launch record cannot be read (the launch record names \"KR_SESSION\", \
             which is not a variable a launch sets), so the program runs as typed"
        ),
        "{said}"
    );
    let report = shell.report("reserved");
    assert_eq!(report["registered"], "no");
    assert_eq!(
        report["relaunch"], "unset",
        "no variable the record names reaches the program"
    );
}

/// KR-REQ-12.07: a launcher that goes away after its admission and before it says it is going
/// leaves nothing: the registration is taken back and the instance given back, and a retry of the
/// same invocation is admitted.
#[test]
fn kr_req_12_07_a_launch_that_never_goes_is_rolled_back() {
    let shell = Shell::new();
    let answer = shell.establish();
    let registration = Shell::registration(&answer);
    let mut held = shell.launcher(&shell.executable, &Shell::answered(), Some(20_000));
    shell.prepare(&mut held, Some(&answer), "held", &[]);
    let mut held = held.spawn().expect("the launcher starts");
    eventually("the registration is published on the admission", || {
        registration.exists()
    });
    assert_eq!(
        shell.broker.live_bindings().len(),
        1,
        "the admission bound the instance"
    );
    let _ = held.kill();
    let _ = held.wait();
    eventually("and taken back when the launch does not go", || {
        !registration.exists()
    });
    assert!(
        shell.broker.live_bindings().is_empty(),
        "its binding went with it"
    );

    let child = shell.launch(&answer, "retry", &[]);
    let report = shell.report("retry");
    assert_eq!(report["registered"], "yes", "the retry is admitted");
    let _ = finish(child);
}

/// KR-REQ-12.07: a launch whose admission cannot be delivered, because its launcher went away
/// between the registration being published and the admission being written, gives its instance and
/// its binding back before it takes the registration down, so nobody who finds the registration
/// gone finds the launch still holding the instance. The two steps of taking such a launch back are
/// held apart, and what is true between them is looked at.
#[test]
fn kr_req_12_07_an_undelivered_admission_gives_the_launch_back_before_the_registration_goes() {
    let shell = Shell::new();
    let answer = shell.establish();
    let registration = Shell::registration(&answer);
    let (published, deliver) = shell.backends.pause_before_admitting();
    let (unpublishing, finish_unpublishing) = shell.backends.pause_before_unpublishing();
    let mut launcher = shell.launcher(&shell.executable, &Shell::answered(), None);
    shell.prepare(&mut launcher, Some(&answer), "undelivered", &[]);
    let mut launcher = launcher.spawn().expect("the launcher starts");

    shell
        .runtime
        .block_on(async { tokio::time::timeout(LIVENESS, published).await })
        .expect("the registration is published")
        .expect("and the backend waits to write the admission");
    assert!(registration.exists());
    let instance = Shell::registered_instance(&answer);
    assert_eq!(
        shell.broker.live_bindings().len(),
        1,
        "the launch holds a binding while its admission is not written"
    );
    // The launcher goes away before it is admitted, so the admission has nobody to reach.
    let _ = launcher.kill();
    let _ = launcher.wait();
    deliver.send(()).expect("the backend waits");

    // Between the two steps of taking the launch back: the first is done and the second is not.
    shell
        .runtime
        .block_on(async { tokio::time::timeout(LIVENESS, unpublishing).await })
        .expect("the admission fails")
        .expect("and the backend stops while it takes the launch back");
    assert!(
        shell.broker.live_bindings().is_empty() && shell.broker.binding_state(instance).is_err(),
        "the instance and its binding are given back before the registration is taken down"
    );
    assert!(
        registration.exists(),
        "and the registration is taken down after, never before"
    );
    finish_unpublishing.send(()).expect("the backend waits");

    // The backend is free for a retry once it is unbound, which is after the registration goes.
    eventually(
        "the registration goes and the backend is free again",
        || {
            !registration.exists()
                && matches!(
                    shell.backends.state_of(instance),
                    Some(BackendState::Unbound)
                )
        },
    );
    assert!(
        shell
            .backends
            .launch_failure_of(answer.prompt_generation)
            .is_some_and(|why| !why.is_empty()),
        "the backend's record keeps why the admission was not delivered"
    );
    let child = shell.launch(&answer, "again", &[]);
    assert_eq!(
        shell.report("again")["registered"],
        "yes",
        "a retry is admitted"
    );
    let _ = finish(child);
}

/// KR-REQ-12.07: a second launcher that presents itself to a backend a launch already holds is
/// refused and its program runs as typed, and the first launch is left as it was: its program
/// still runs, its instance is still bound and its registration is still published.
#[test]
fn kr_req_12_07_a_second_launch_for_a_backend_a_launch_holds_runs_as_typed_and_leaves_the_first() {
    let shell = Shell::new();
    let answer = shell.establish();
    let registration = Shell::registration(&answer);
    let mut first = shell.launch(&answer, "first", &[("LINGER", "120")]);
    let held = shell.report("first");
    assert_eq!(held["registered"], "yes", "the first launch is admitted");
    let instance = instance_of(&held);
    let pid: i32 = held["pid"].parse().expect("the first program's identifier");

    let second = shell.launch(&answer, "second", &[]);
    assert_typed(
        &shell.report("second"),
        "a launcher for a backend a launch holds",
    );
    let (status, said) = finish(second);
    assert!(status.success(), "{said}");

    assert!(running(pid), "the first program runs on");
    assert!(
        shell.broker.binding_state(instance).is_ok(),
        "its instance is still bound"
    );
    assert!(registration.exists(), "and its registration is published");
    let _ = first.kill();
    let _ = first.wait();
    eventually("the instance ends with its program", || {
        shell.broker.binding_state(instance).is_err()
    });
}

/// KR-REQ-12.07: a launcher stopped before it looked, whose line then ended, still runs the
/// invocation as typed when it is resumed: what was typed is in its variable's file name.
#[test]
fn kr_req_12_07_a_launcher_resumed_after_its_line_ended_runs_as_typed() {
    let shell = Shell::new();
    let answer = shell.establish();
    let mut stopped = sh(
        r#"kill -STOP $$; exec "$LAUNCHER" launch -- "$PROGRAM" claude -c "$SCRIPT" "$FLAG" "$VALUE""#,
    );
    shell.prepare(&mut stopped, Some(&answer), "resumed", &[]);
    stopped
        .env("LAUNCHER", &shell.placed.forwarder)
        .env("PROGRAM", &shell.executable)
        .env("SCRIPT", SCRIPT)
        .env("FLAG", fixture::FLAGS[0])
        .env("VALUE", fixture::FLAGS[1]);
    let child = stopped.spawn().expect("the shell starts");
    wait_stopped(child.id());
    shell.backends.line_ended(answer.prompt_generation);
    let resumed = std::process::Command::new("kill")
        .arg("-CONT")
        .arg(child.id().to_string())
        .status()
        .expect("the launcher is resumed");
    assert!(resumed.success());
    let _ = finish(child);
    assert_typed(
        &shell.report("resumed"),
        "a launcher resumed after its line ended",
    );
}

/// Waits until the program's hook has run and its report was applied or refused.
fn hooked(shell: &Shell, name: &str) {
    eventually("the program's hook has run", || {
        shell.reports.join(format!("{name}.hooked")).exists()
    });
}

/// The thread one instance has selected, where it has one.
fn selected(shell: &Shell, instance: ApplicationInstanceId) -> Option<String> {
    shell
        .broker
        .binding_state(instance)
        .ok()
        .and_then(|state| state.thread_id.0.map(|thread| thread.to_string()))
}

/// KR-REQ-11.34, KR-REQ-05.09: the program's own hook is admitted against the registration its
/// launch published, and its report selects the thread. A program replaced between its admission
/// and its exec, whose path is put back before its first hook, has every bridge refused: the
/// kernel's record of what the process runs decides, not the path.
#[test]
fn kr_req_11_34_the_launched_program_s_hook_moves_the_binding_and_a_replaced_one_is_refused() {
    let shell = Shell::new();
    let hook = shell.placed.forwarder.display().to_string();
    let answer = shell.establish();
    let child = shell.launch(
        &answer,
        "hooked",
        &[
            ("HOOK", hook.as_str()),
            ("HOOK_EVENT", SESSION_START),
            ("LINGER", "3"),
        ],
    );
    let instance = instance_of(&shell.report("hooked"));
    hooked(&shell, "hooked");
    eventually("the hook's report selects the thread", || {
        selected(&shell, instance).as_deref() == Some(THREAD)
    });
    let _ = finish(child);

    // Replaced while the launcher waits to be told its launch is committed, and put back once it
    // runs.
    let (program, another) = shells();
    let swapped = shell.placed.host.root().join("bin").join("swapped");
    std::os::unix::fs::symlink(program, &swapped).expect("the program");
    let answer = shell.establish_for(&swapped);
    let go = shell.placed.host.root().join("go-swapped");
    let go_text = go.display().to_string();
    let changed = shell.placed.host.root().join("swapped.changed");
    let (arrived, release) = shell.backends.pause_before_confirming();
    let mut held = shell.launcher_until(&swapped, &Shell::answered(), &changed);
    shell.prepare(
        &mut held,
        Some(&answer),
        "swapped",
        &[
            ("HOOK", hook.as_str()),
            ("HOOK_EVENT", SESSION_START),
            ("WAIT_FOR", go_text.as_str()),
            ("LINGER", "2"),
        ],
    );
    let mut held = held.spawn().expect("the launcher starts");
    shell.at_the_confirmation(arrived);
    retarget(&swapped, another);
    std::fs::write(&changed, "").expect("the change is complete");
    release.send(()).expect("the launch goes on");
    let report = shell.report_from("swapped", &mut held);
    assert_eq!(report["registered"], "yes", "the launch went ahead");
    retarget(&swapped, program);
    std::fs::write(&go, "").expect("the hook may run");
    let instance = instance_of(&report);
    hooked(&shell, "swapped");
    assert_eq!(
        selected(&shell, instance),
        None,
        "the hook of a program that is not the one hashed moves nothing"
    );
    let _ = finish(held);
}

/// KR-REQ-11.34: a package that installs no bridge of its own has the hook its program runs
/// admitted when it runs the forwarder the installation registers, which an update keeps current,
/// and not when it runs the launcher's own copy, which is another file: the bridge a launch admits
/// is the registered forwarder's, not the launcher's. Control: the registered forwarder's hook moves
/// the binding, which the launcher's copy, run the same way, does not.
#[test]
fn kr_req_11_34_a_hook_is_admitted_through_the_registered_forwarder_and_not_through_another_copy() {
    let shell = Shell::registering_another_forwarder();
    let registered = shell.registered.display().to_string();
    let launcher = shell.placed.forwarder.display().to_string();
    assert_ne!(
        registered, launcher,
        "the two forwarders are different files"
    );

    let answer = shell.establish();
    let through_registered = shell.launch(
        &answer,
        "registered",
        &[
            ("HOOK", registered.as_str()),
            ("HOOK_EVENT", SESSION_START),
            ("LINGER", "3"),
        ],
    );
    let instance = instance_of(&shell.report("registered"));
    hooked(&shell, "registered");
    eventually("the registered forwarder's hook selects the thread", || {
        selected(&shell, instance).as_deref() == Some(THREAD)
    });
    let _ = finish(through_registered);

    let answer = shell.establish();
    let through_launcher = shell.launch(
        &answer,
        "launcher",
        &[
            ("HOOK", launcher.as_str()),
            ("HOOK_EVENT", SESSION_START),
            ("LINGER", "2"),
        ],
    );
    let instance = instance_of(&shell.report("launcher"));
    hooked(&shell, "launcher");
    assert_eq!(
        selected(&shell, instance),
        None,
        "the hook of another copy of the forwarder moves nothing"
    );
    let _ = finish(through_launcher);
}

/// KR-REQ-05.09: a connection that says nothing holds only its own admission: the program's hook
/// is admitted meanwhile. Beyond the bound a connection is closed unread.
#[test]
fn kr_req_05_09_admissions_run_beside_each_other_up_to_their_bound() {
    let shell = Shell::new();
    let hook = shell.placed.forwarder.display().to_string();
    let endpoint_of = |answer: &CommandBackend| {
        let record: serde_json::Value = serde_json::from_slice(
            &std::fs::read(Shell::directory(answer).join("launch")).expect("the record"),
        )
        .expect("JSON");
        PathBuf::from(record["endpoint"].as_str().expect("an endpoint"))
    };
    let answer = shell.establish();
    let silent =
        std::os::unix::net::UnixStream::connect(endpoint_of(&answer)).expect("a silent connection");
    let child = shell.launch(
        &answer,
        "beside",
        &[
            ("HOOK", hook.as_str()),
            ("HOOK_EVENT", SESSION_START),
            ("LINGER", "2"),
        ],
    );
    let instance = instance_of(&shell.report("beside"));
    hooked(&shell, "beside");
    assert_eq!(
        selected(&shell, instance).as_deref(),
        Some(THREAD),
        "the hook was admitted while the silent connection waited"
    );
    let _ = finish(child);
    drop(silent);

    let answer = shell.establish();
    let endpoint = endpoint_of(&answer);
    let held: Vec<_> = (0..kr_worker::broker::commands::MAX_CONCURRENT_ADMISSIONS)
        .map(|_| std::os::unix::net::UnixStream::connect(&endpoint).expect("a connection"))
        .collect();
    std::thread::sleep(Duration::from_millis(200));
    let beyond = std::os::unix::net::UnixStream::connect(&endpoint).expect("one more");
    beyond
        .set_read_timeout(Some(Duration::from_secs(2)))
        .expect("bounded");
    let mut byte = [0_u8; 1];
    let read = std::io::Read::read(&mut &beyond, &mut byte);
    assert!(
        matches!(read, Ok(0)),
        "the connection beyond the bound is closed unread, well before a first frame is due: \
         {read:?}"
    );
    drop(held);
}

/// A backend directory made by hand around `endpoint`: its credential, its launch record, and an
/// answer naming a registration whose file name places the two added flags after the typed vector.
fn hand_made_backend(shell: &Shell, directory: &Path, endpoint: &Path) -> CommandBackend {
    hand_made_backend_at(shell, directory, endpoint, Shell::typed().len())
}

/// The same, for a typed vector of `typed` arguments.
fn hand_made_backend_at(
    shell: &Shell,
    directory: &Path,
    endpoint: &Path,
    typed: usize,
) -> CommandBackend {
    hand_made_backend_declaring(shell, directory, endpoint, typed, 2, &[])
}

/// The same, for a typed vector of `typed` arguments to which `added` flags were added, whose
/// record names `variables` for the launcher to set once the launch is committed.
fn hand_made_backend_declaring(
    shell: &Shell,
    directory: &Path,
    endpoint: &Path,
    typed: usize,
    added: usize,
    variables: &[(&str, &str)],
) -> CommandBackend {
    kr_ipc::paths::create_new_owner_only_file(
        &directory.join("credential"),
        "09".repeat(32).as_bytes(),
    )
    .expect("a credential");
    let record = serde_json::json!({
        "endpoint": endpoint.display().to_string(),
        "credential": directory.join("credential").display().to_string(),
        "variables": variables
            .iter()
            .map(|(name, value)| serde_json::json!({ "name": name, "value": value }))
            .collect::<Vec<_>>(),
    });
    kr_ipc::paths::write_owner_only_file(&directory.join("launch"), record.to_string().as_bytes())
        .expect("a launch record");
    CommandBackend {
        session_id: session(),
        prompt_generation: PromptGeneration::new(1),
        environment: vec![EnvironmentVariable {
            name: "KR_REGISTRATION".to_owned(),
            value: directory
                .join(format!("registration.{typed}.{added}"))
                .display()
                .to_string(),
        }],
        launcher: shell.placed.forwarder.display().to_string(),
    }
}

/// A private directory for a backend made by hand.
fn private(shell: &Shell, name: &str) -> PathBuf {
    let directory = shell.placed.host.root().join(name);
    std::fs::create_dir_all(&directory).expect("a directory");
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))
            .expect("private");
    }
    directory
}

/// KR-REQ-12.07: the session closed after the launch was admitted and before it went: the
/// admission ends with the backend at once, its guard giving the instance back, and the launcher,
/// which is never told its launch is committed, runs what was typed.
#[test]
fn kr_req_12_07_a_launch_whose_session_closed_before_it_went_runs_as_typed() {
    let shell = Shell::new();
    let answer = shell.establish();
    let registration = Shell::registration(&answer);
    // Held past the backend's going deadline, so an admission that outlived its backend would give
    // the instance back only when that deadline fired.
    let mut held = shell.launcher(&shell.executable, &Shell::answered(), Some(3000));
    shell.prepare(&mut held, Some(&answer), "closed", &[]);
    let held = held.spawn().expect("the launcher starts");
    eventually("the launch is admitted", || registration.exists());
    let admitted_at = Instant::now();
    let instance = Shell::registered_instance(&answer);
    let _ = shell.backends.close();
    eventually("the admission ends with its backend", || {
        shell.broker.binding_state(instance).is_err()
    });
    assert!(
        admitted_at.elapsed() < kr_worker::broker::commands::GOING_DEADLINE,
        "the instance was given back when the backend was retired, not when the launch timed out: \
         {:?}",
        admitted_at.elapsed()
    );
    let _ = finish(held);
    assert_typed(
        &shell.report("closed"),
        "a launch whose session closed before it went",
    );
}

/// KR-REQ-12.07: the session closed after the launch was committed and before the launcher was told:
/// the launcher, which execs with the integration's flags only when it is told, runs what was typed.
#[test]
fn kr_req_12_07_a_launch_whose_session_closed_before_it_was_confirmed_runs_as_typed() {
    let shell = Shell::new();
    let (arrived, _release) = shell.backends.pause_before_confirming();
    let answer = shell.establish();
    let child = shell.launch(&answer, "unconfirmed", &[]);
    shell
        .runtime
        .block_on(async { tokio::time::timeout(LIVENESS, arrived).await })
        .expect("the launch is committed")
        .expect("and paused before the launcher is told");
    let _ = shell.backends.close();
    let _ = finish(child);
    assert_typed(
        &shell.report("unconfirmed"),
        "a launch whose session closed before it was confirmed",
    );
}

/// KR-REQ-12.07: a backend being launched when its line ends, or when a later line is resolved, is
/// retired by its rollback rather than handed back unbound, so a retry of the old answer runs as
/// typed.
#[test]
fn kr_req_12_07_a_launch_rolled_back_after_its_line_ended_retires_its_backend() {
    let shell = Shell::new();
    for (case, end) in [
        (
            "line",
            Box::new(|shell: &Shell, answer: &CommandBackend| {
                shell.backends.line_ended(answer.prompt_generation);
            }) as Box<dyn Fn(&Shell, &CommandBackend)>,
        ),
        (
            "later",
            Box::new(|shell: &Shell, _: &CommandBackend| {
                let _ = shell.establish();
            }),
        ),
    ] {
        let answer = shell.establish();
        let registration = Shell::registration(&answer);
        let mut held = shell.launcher(&shell.executable, &Shell::answered(), Some(20_000));
        shell.prepare(&mut held, Some(&answer), &format!("{case}-held"), &[]);
        let mut held = held.spawn().expect("the launcher starts");
        eventually("the launch is admitted", || registration.exists());
        end(&shell, &answer);
        let _ = held.kill();
        let _ = held.wait();
        eventually("the launch is rolled back", || !registration.exists());
        assert!(
            shell.broker.live_bindings().is_empty(),
            "{case}: its binding went with it"
        );
        let retry = format!("{case}-retry");
        let _ = finish(shell.launch(&answer, &retry, &[]));
        assert_typed(
            &shell.report(&retry),
            &format!("a retry after its {case} ended"),
        );
        assert!(
            !Shell::directory(&answer).join("credential").exists(),
            "{case}: the backend was retired"
        );
    }
}

/// KR-REQ-05.09: a hello from a process the program did not start, waiting while the launch is
/// committed and the process still runs the launcher, cannot decide whether the program executes
/// what was hashed: it is refused before that is asked, and the program's own hook is admitted.
#[test]
fn kr_req_05_09_a_hello_that_is_not_the_program_s_own_decides_nothing() {
    let shell = Shell::new();
    let hook = shell.placed.forwarder.display().to_string();
    let (arrived, release) = shell.backends.pause_before_confirming();
    let answer = shell.establish();
    let registration = Shell::registration(&answer);
    let child = shell.launch(
        &answer,
        "own",
        &[
            ("HOOK", hook.as_str()),
            ("HOOK_EVENT", SESSION_START),
            ("LINGER", "2"),
        ],
    );
    shell
        .runtime
        .block_on(async { tokio::time::timeout(LIVENESS, arrived).await })
        .expect("the launch is committed")
        .expect("and paused before the launcher is told");
    // This test's own forwarder: the session's user, with the registration and its credential, and
    // not started by the program.
    let mut stranger = shell.placed.command(&["claude-code", "hook"]);
    stranger.env("KR_REGISTRATION", &registration);
    let ran = common::run_with_input(stranger, SESSION_START.as_bytes());
    assert_eq!(
        ran.code,
        Some(0),
        "a refused hook answers neutrally: {}",
        ran.stderr
    );
    let _ = release.send(());
    let report = shell.report("own");
    assert_eq!(report["registered"], "yes", "the launch went ahead");
    let instance = instance_of(&report);
    hooked(&shell, "own");
    assert_eq!(
        selected(&shell, instance).as_deref(),
        Some(THREAD),
        "the program's own hook is admitted"
    );
    let _ = finish(child);
}

/// KR-REQ-12.07: an endpoint whose queue is full cannot hold the launcher past its deadline: it runs
/// what was typed. On Linux a blocking connect would wait for room that never comes; macOS refuses
/// such a connect at once.
#[test]
fn kr_req_12_07_a_full_endpoint_queue_cannot_hold_the_launcher() {
    let shell = Shell::new();
    let directory = private(&shell, "f");
    let endpoint = directory.join("e.sock");
    let listener = std::os::unix::net::UnixListener::bind(&endpoint).expect("an endpoint");
    rustix::net::listen(&listener, 0).expect("its queue holds one connection");
    let _queued = std::os::unix::net::UnixStream::connect(&endpoint).expect("which this takes");
    let answer = hand_made_backend(&shell, &directory, &endpoint);
    let started = Instant::now();
    let (_, said) = finish(shell.launch(&answer, "full", &[]));
    assert!(
        started.elapsed() < kr_hook::launch::ADMISSION_DEADLINE + Duration::from_secs(3),
        "it gave up by its deadline: {:?}, {said}",
        started.elapsed()
    );
    assert_typed(&shell.report("full"), "an endpoint whose queue is full");
    drop(listener);
}

/// KR-REQ-12.07: an admission that trickles in a byte at a time cannot hold the launcher past its
/// deadline: each read is given only the time left, and the launcher runs what was typed.
#[test]
fn kr_req_12_07_an_admission_that_trickles_in_cannot_hold_the_launcher() {
    use std::io::{Read as _, Write as _};
    let shell = Shell::new();
    let directory = private(&shell, "t");
    let endpoint = directory.join("e.sock");
    let listener = std::os::unix::net::UnixListener::bind(&endpoint).expect("an endpoint");
    let serving = std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let mut byte = [0_u8; 1];
        while matches!(stream.read(&mut byte), Ok(1)) && byte[0] != b'\n' {}
        for byte in b"{\"kr_launch\":{\"admitted\":true}}\n" {
            if stream.write_all(&[*byte]).is_err() {
                return;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        std::thread::sleep(Duration::from_secs(2));
    });
    let answer = hand_made_backend(&shell, &directory, &endpoint);
    let started = Instant::now();
    let (_, said) = finish(shell.launch(&answer, "trickle", &[]));
    let took = started.elapsed();
    assert!(
        took < kr_hook::launch::ADMISSION_DEADLINE + Duration::from_secs(3),
        "it gave up by its deadline, not when the answer was whole: {took:?}, {said}"
    );
    assert_typed(&shell.report("trickle"), "an admission that trickled in");
    let _ = serving.join();
}

/// Runs a launch against a backend made by hand that admits it, reads that the launcher is going and
/// answers with exactly `answer`, then lets the connection go. Returns what the launcher said; the
/// program ran as typed.
fn launch_answered_going_with(name: &str, answer: Vec<u8>) -> String {
    use std::io::{Read as _, Write as _};

    fn line(stream: &mut std::os::unix::net::UnixStream) {
        let mut byte = [0_u8; 1];
        while matches!(stream.read(&mut byte), Ok(1)) && byte[0] != b'\n' {}
    }

    let shell = Shell::new();
    let directory = private(&shell, "c");
    let endpoint = directory.join("e.sock");
    let listener = std::os::unix::net::UnixListener::bind(&endpoint).expect("an endpoint");
    let serving = std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        line(&mut stream);
        if stream
            .write_all(b"{\"kr_launch\":{\"admitted\":true}}\n")
            .is_err()
        {
            return;
        }
        line(&mut stream);
        let _ = stream.write_all(&answer);
    });
    let backend = hand_made_backend(&shell, &directory, &endpoint);
    let (_, said) = finish(shell.launch(&backend, name, &[]));
    assert_typed(&shell.report(name), "a launch the backend refused");
    let _ = serving.join();
    said
}

/// What the launcher says of a launch that was not committed, from what it said, or none.
fn refusal_said(said: &str) -> Option<&str> {
    let begin = "kr-hook: the backend did not commit this launch (";
    let end = "), so the program runs as typed";
    let from = said.find(begin)? + begin.len();
    let to = said[from..].find(end)? + from;
    Some(&said[from..to])
}

/// KR-REQ-12.07: a backend that answers a launch that said it is going with a refusal and its
/// reason has the reason said, as the launcher says why a launch did not commit, and the program
/// runs as typed. The answer is a frame that is not a commit; one that has no reason is not one
/// the launcher can say.
#[test]
fn kr_req_12_07_a_launcher_reads_the_refusal_frame_and_shows_its_text() {
    let reason = "the gateway could not listen on /run/gw.sock: it holds a file; kr does not remove \
                  what it did not make; if you do not need it, move it away, then run the command \
                  again";
    let said = launch_answered_going_with(
        "r",
        serde_json::json!({ "kr_launch": { "committed": false, "failed": reason } })
            .to_string()
            .into_bytes()
            .into_iter()
            .chain(*b"\n")
            .collect(),
    );
    assert_eq!(refusal_said(&said), Some(reason), "{said}");

    for (case, answer) in [
        (
            "a refusal with no reason",
            r#"{"kr_launch":{"committed":false}}"#,
        ),
        (
            "a reason that is not text",
            r#"{"kr_launch":{"committed":false,"failed":7}}"#,
        ),
        (
            "a reason that is only controls",
            r#"{"kr_launch":{"committed":false,"failed":"\n\t"}}"#,
        ),
        (
            "a frame that is not a commit",
            r#"{"kr_launch":{"admitted":true}}"#,
        ),
    ] {
        let said = launch_answered_going_with("o", format!("{answer}\n").into_bytes());
        assert_eq!(
            refusal_said(&said),
            Some("the backend answered something other than a commit"),
            "{case}: {said}"
        );
    }
}

/// KR-REQ-12.07: the reason a backend gives is cleaned before the launcher says it: its control
/// characters are replaced and at most 512 bytes of it are kept, cut at a character boundary, so
/// what a backend sends cannot move a person's terminal or fill it.
#[test]
fn kr_req_12_07_a_launcher_cleans_and_cuts_a_refusal_text() {
    let reason = format!("\u{1b}[31mred\u{7}\nnext\r{}", "\u{e9}".repeat(600));
    let said = launch_answered_going_with(
        "c",
        format!(
            "{}\n",
            serde_json::json!({ "kr_launch": { "committed": false, "failed": reason } })
        )
        .into_bytes(),
    );
    let shown = refusal_said(&said).unwrap_or_else(|| panic!("a refusal was said: {said:?}"));
    assert!(
        shown.starts_with(" [31mred  next "),
        "its controls were replaced: {shown:?}"
    );
    assert!(
        shown.chars().all(|character| !character.is_control()),
        "{shown:?}"
    );
    assert!(shown.len() <= 512, "{}", shown.len());
    assert!(shown.len() > 500, "{}", shown.len());
    assert!(
        said.matches('\u{1b}').count() == 0,
        "no escape reached the terminal: {said:?}"
    );
}

/// KR-REQ-12.07: a connection that ends in the middle of the backend's answer to a launch that said
/// it is going is said to have ended in the middle of an answer, and the program runs as typed: a
/// refusal that was only partly written is not read as one.
#[test]
fn kr_req_12_07_a_refusal_cut_in_the_middle_is_not_read_as_one() {
    let said = launch_answered_going_with(
        "p",
        br#"{"kr_launch":{"committed":false,"failed":"the gateway could"#.to_vec(),
    );
    assert_eq!(
        refusal_said(&said),
        Some("the endpoint closed in the middle of an answer"),
        "{said}"
    );
}

/// KR-REQ-12.07: a launcher stopped before it looked, whose session then closed, runs what was
/// typed when it is resumed: nothing of the backend is left, and the variable's file name says what
/// was typed.
#[test]
fn kr_req_12_07_a_launcher_resumed_after_its_session_closed_runs_as_typed() {
    let shell = Shell::new();
    let answer = shell.establish();
    let mut stopped = sh(
        r#"kill -STOP $$; exec "$LAUNCHER" launch -- "$PROGRAM" claude -c "$SCRIPT" "$FLAG" "$VALUE""#,
    );
    shell.prepare(&mut stopped, Some(&answer), "orphaned", &[]);
    stopped
        .env("LAUNCHER", &shell.placed.forwarder)
        .env("PROGRAM", &shell.executable)
        .env("SCRIPT", SCRIPT)
        .env("FLAG", fixture::FLAGS[0])
        .env("VALUE", fixture::FLAGS[1]);
    let child = stopped.spawn().expect("the shell starts");
    wait_stopped(child.id());
    let _ = shell.backends.close();
    assert!(
        !Shell::directory(&answer).exists(),
        "the session's backends are gone"
    );
    let resumed = std::process::Command::new("kill")
        .arg("-CONT")
        .arg(child.id().to_string())
        .status()
        .expect("the launcher is resumed");
    assert!(resumed.success());
    let _ = finish(child);
    assert_typed(
        &shell.report("orphaned"),
        "a launcher resumed after its session closed",
    );
}

/// The program for the mapping case: python, which writes the same report as the shell script, maps
/// the file `MAP_FILE` names read-only, and runs its hook while the mapping is there.
const MAPPING_PROGRAM: &str = r#"import mmap, os, subprocess, sys, time
report = os.environ["REPORT"]
mapped = open(os.environ["MAP_FILE"], "rb")
view = mmap.mmap(mapped.fileno(), 0, access=mmap.ACCESS_READ)
registration = os.environ.get("KR_REGISTRATION", "")
lines = ["pid=%d" % os.getpid()]
if registration and os.path.isfile(registration):
    lines.append("registered=yes")
    lines += ["registration." + line for line in open(registration).read().splitlines()]
else:
    lines.append("registered=no")
lines.append("variable=" + (registration or "none"))
lines.append("args=" + "|".join(sys.argv))
with open(report + ".part", "w") as out:
    out.write("\n".join(lines) + "\n")
os.rename(report + ".part", report)
with open(report + ".hook", "w") as out:
    subprocess.run([os.environ["HOOK"], "claude-code", "hook"], input=os.environ["HOOK_EVENT"].encode(), stdout=out, stderr=out)
with open(report + ".hooked", "w") as out:
    out.write("done\n")
time.sleep(float(os.environ.get("LINGER", "0")))
"#;

/// The python3 interpreter itself, not a command that finds one: macOS's `/usr/bin/python3` picks
/// its tool by the name it was run as, which a link named otherwise does not carry.
fn python3() -> PathBuf {
    let command = [
        "/usr/bin/python3",
        "/usr/local/bin/python3",
        "/opt/homebrew/bin/python3",
    ]
    .into_iter()
    .find(|candidate| Path::new(candidate).exists())
    .expect("a python3 for the mapping case");
    let found = std::process::Command::new(command)
        .args([
            "-c",
            "import os, sys; print(os.path.realpath(sys.executable))",
        ])
        .output()
        .expect("python3 runs");
    PathBuf::from(String::from_utf8_lossy(&found.stdout).trim())
}

/// KR-REQ-05.09: a program replaced between its admission and its exec by one that maps the hashed
/// program as data, and runs its hook while it does, is refused: the kernel's record of what the
/// process executes decides, not what it maps.
#[test]
fn kr_req_05_09_a_replacement_that_maps_the_hashed_program_is_refused() {
    let shell = Shell::new();
    let hook = shell.placed.forwarder.display().to_string();
    let (program, _) = shells();
    let path = shell.placed.host.root().join("bin").join("mapped");
    std::os::unix::fs::symlink(program, &path).expect("the program");
    let typed = vec![
        "claude".to_owned(),
        "-c".to_owned(),
        MAPPING_PROGRAM.to_owned(),
    ];
    // Found before anything starts: it runs a program of its own, which on a loaded machine can take
    // longer than a launcher waits.
    let python = python3();
    let answer = shell.establish_with(&path, &typed);
    let changed = shell.placed.host.root().join("mapped.changed");
    let (arrived, release) = shell.backends.pause_before_confirming();
    let mut held = shell.launcher_until(&path, &Shell::answered_for(&typed), &changed);
    let mapped = program.display().to_string();
    shell.prepare(
        &mut held,
        Some(&answer),
        "mapped",
        &[
            ("HOOK", hook.as_str()),
            ("HOOK_EVENT", SESSION_START),
            ("MAP_FILE", mapped.as_str()),
            ("LINGER", "2"),
        ],
    );
    let mut held = held.spawn().expect("the launcher starts");
    shell.at_the_confirmation(arrived);
    retarget(&path, &python);
    std::fs::write(&changed, "").expect("the change is complete");
    release.send(()).expect("the launch goes on");
    let report = shell.report_from("mapped", &mut held);
    assert_eq!(report["registered"], "yes", "the launch went ahead");
    let instance = instance_of(&report);
    hooked(&shell, "mapped");
    assert_eq!(
        selected(&shell, instance),
        None,
        "the hook of a program that only maps the hashed one moves nothing"
    );
    let _ = finish(held);
}

/// KR-REQ-05.09: on Linux, the program rewritten in place after it was hashed, one byte changed and
/// its modification time put back, is refused: its change time says it was written since, and its
/// bytes are no longer the ones that were hashed.
#[cfg(target_os = "linux")]
#[test]
fn kr_req_05_09_a_program_rewritten_in_place_after_it_was_hashed_is_refused() {
    let shell = Shell::new();
    let hook = shell.placed.forwarder.display().to_string();
    let program = shell.placed.host.root().join("bin").join("rewritten");
    // A copy of the program, which Linux runs anywhere, placed by a process of its own: see
    // `rewrite_in_place`.
    kr_ipc::testing::place_program(Path::new("/bin/bash"), &program);
    let answer = shell.establish_for(&program);
    // The changed bytes are made before the launch, in a file nothing runs, so the window holds
    // only the write itself.
    let mut bytes = std::fs::read(&program).expect("the program's bytes");
    // The file's last byte, in its section headers, which nothing reads to run it.
    if let Some(last) = bytes.last_mut() {
        *last ^= 0xff;
    }
    let staged = shell.placed.host.root().join("rewritten.bytes");
    std::fs::write(&staged, &bytes).expect("the changed bytes, staged");
    let modified = std::fs::metadata(&program)
        .and_then(|metadata| metadata.modified())
        .expect("its modification time");
    let changed = shell.placed.host.root().join("rewritten.changed");
    let (arrived, release) = shell.backends.pause_before_confirming();
    let mut held = shell.launcher_until(&program, &Shell::answered(), &changed);
    shell.prepare(
        &mut held,
        Some(&answer),
        "rewritten",
        &[
            ("HOOK", hook.as_str()),
            ("HOOK_EVENT", SESSION_START),
            ("LINGER", "2"),
        ],
    );
    let mut held = held.spawn().expect("the launcher starts");
    shell.at_the_confirmation(arrived);
    rewrite_in_place(&staged, &program, modified);
    // Nothing holds the program open for writing now: the launcher may execute it.
    std::fs::write(&changed, "").expect("the change is complete");
    release.send(()).expect("the launch goes on");
    let report = shell.report_from("rewritten", &mut held);
    assert_eq!(report["registered"], "yes", "the launch went ahead");
    let instance = instance_of(&report);
    hooked(&shell, "rewritten");
    assert_eq!(
        selected(&shell, instance),
        None,
        "the hook of a program written since it was hashed moves nothing"
    );
    let _ = finish(held);
}

/// A thread a program starts a new session with after it execs another program.
const SECOND_THREAD: &str = "9b2e6f10-7c4d-4e8a-a1f3-2d5c8b0e4f22";

/// KR-REQ-05.09: a program whose first hook was admitted, and which then execs another program in
/// its own process, gets no bridge for the other: every bridge is checked against the kernel's
/// record of what the process executes now.
#[test]
fn kr_req_05_09_a_program_that_execs_another_gets_no_bridge_for_it() {
    let shell = Shell::new();
    let hook = shell.placed.forwarder.display().to_string();
    let (_, another) = shells();
    let second = SESSION_START.replace(THREAD, SECOND_THREAD);
    let then_exec = another.display().to_string();
    let answer = shell.establish();
    let child = shell.launch(
        &answer,
        "execs",
        &[
            ("HOOK", hook.as_str()),
            ("HOOK_EVENT", SESSION_START),
            ("HOOK_EVENT_2", second.as_str()),
            ("THEN_EXEC", then_exec.as_str()),
        ],
    );
    let instance = instance_of(&shell.report("execs"));
    hooked(&shell, "execs");
    assert_eq!(
        selected(&shell, instance).as_deref(),
        Some(THREAD),
        "the program's own hook is admitted"
    );
    eventually("the other program's hook has run", || {
        shell.reports.join("execs.hooked2").exists()
    });
    assert_eq!(
        selected(&shell, instance).as_deref(),
        Some(THREAD),
        "the hook of the program it execed moves nothing"
    );
    let _ = finish(child);
}

/// KR-REQ-12.07: a backend that drains the launcher's presentation a byte at a time cannot hold it
/// past its deadline, however large the presentation: every write waits for readiness only as long
/// as is left.
#[test]
fn kr_req_12_07_a_slowly_drained_presentation_cannot_hold_the_launcher() {
    use std::io::Read as _;
    let shell = Shell::new();
    let directory = private(&shell, "d");
    let endpoint = directory.join("e.sock");
    let listener = std::os::unix::net::UnixListener::bind(&endpoint).expect("an endpoint");
    let serving = std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let mut byte = [0_u8; 1];
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(20) && matches!(stream.read(&mut byte), Ok(1))
        {
            std::thread::sleep(Duration::from_millis(20));
        }
    });
    // Six arguments of 96 KiB each: more than any socket buffer holds, and inside every
    // platform's bound on one argument and on all of them.
    let mut typed = Shell::typed();
    typed.extend((0..6).map(|index| format!("{index}{}", "x".repeat(96 * 1024))));
    let answer = hand_made_backend_at(&shell, &directory, &endpoint, typed.len());
    let mut command = shell.launcher(&shell.executable, &Shell::answered_for(&typed), None);
    shell.prepare(&mut command, Some(&answer), "drained", &[]);
    let started = Instant::now();
    let (_, said) = finish(command.spawn().expect("the launcher starts"));
    let took = started.elapsed();
    assert!(
        took < kr_hook::launch::ADMISSION_DEADLINE + Duration::from_secs(3),
        "it gave up by its deadline: {took:?}, {}",
        said.lines().last().unwrap_or_default()
    );
    let report = shell.report("drained");
    assert_eq!(report["registered"], "no", "not admitted");
    assert_eq!(report["variable"], "none", "without the variable");
    assert!(
        !report["args"].contains("--dangerously-load-development-channels"),
        "and without the added flags"
    );
    let _ = serving.join();
}

/// KR-REQ-12.07: a launch record replaced by a FIFO cannot hold the launcher: it is opened without
/// waiting, refused for not being a regular file, and the launcher runs what was typed.
#[test]
fn kr_req_12_07_a_fifo_in_place_of_the_launch_record_cannot_hold_the_launcher() {
    let shell = Shell::new();
    let answer = shell.establish();
    let record = Shell::directory(&answer).join("launch");
    std::fs::remove_file(&record).expect("the record goes");
    let made = std::process::Command::new("mkfifo")
        .arg(&record)
        .status()
        .expect("mkfifo runs");
    assert!(made.success(), "a FIFO in its place");
    let started = Instant::now();
    let (_, said) = finish(shell.launch(&answer, "fifo", &[]));
    assert!(
        started.elapsed() < kr_hook::launch::ADMISSION_DEADLINE + Duration::from_secs(3),
        "it did not wait on the FIFO: {:?}, {said}",
        started.elapsed()
    );
    assert_typed(&shell.report("fifo"), "a launch record that is a FIFO");
}

/// KR-REQ-05.09: on macOS, a file whose code was changed and which kept another file's code
/// directory, established and then replaced by that other file before the exec, is refused: a code
/// directory is kept only when its pages match the file that was hashed.
#[cfg(target_os = "macos")]
#[test]
fn kr_req_05_09_a_code_directory_copied_into_changed_code_vouches_for_nothing() {
    let shell = Shell::new();
    let hook = shell.placed.forwarder.display().to_string();
    let (program, _) = shells();
    // Bash, with one byte of its arm64 slice's first page changed and its signature left as it was.
    let mut bytes = std::fs::read(program).expect("the program's bytes");
    let count = usize::try_from(u32::from_be_bytes(bytes[4..8].try_into().expect("four")))
        .expect("a slice count");
    let record = (0..count)
        .map(|slice| 8 + slice * 20)
        .find(|at| u32::from_be_bytes(bytes[*at..*at + 4].try_into().expect("four")) == 0x0100_000c)
        .expect("an arm64 slice");
    let offset = usize::try_from(u32::from_be_bytes(
        bytes[record + 8..record + 12].try_into().expect("four"),
    ))
    .expect("an offset");
    bytes[offset + 40] ^= 0xff;
    let changed = shell.placed.host.root().join("bin").join("changed");
    std::fs::write(&changed, &bytes).expect("the changed copy, which is hashed and never run");
    let path = shell.placed.host.root().join("bin").join("stale");
    std::os::unix::fs::symlink(&changed, &path).expect("the program");
    let answer = shell.establish_for(&path);
    let replaced = shell.placed.host.root().join("stale.changed");
    let (arrived, release) = shell.backends.pause_before_confirming();
    let mut held = shell.launcher_until(&path, &Shell::answered(), &replaced);
    shell.prepare(
        &mut held,
        Some(&answer),
        "stale",
        &[
            ("HOOK", hook.as_str()),
            ("HOOK_EVENT", SESSION_START),
            ("LINGER", "2"),
        ],
    );
    let mut held = held.spawn().expect("the launcher starts");
    shell.at_the_confirmation(arrived);
    retarget(&path, program);
    std::fs::write(&replaced, "").expect("the change is complete");
    release.send(()).expect("the launch goes on");
    let report = shell.report_from("stale", &mut held);
    assert_eq!(report["registered"], "yes", "the launch went ahead");
    let instance = instance_of(&report);
    hooked(&shell, "stale");
    assert_eq!(
        selected(&shell, instance),
        None,
        "the hook of a program only a copied directory vouched for moves nothing"
    );
    let _ = finish(held);
}

/// KR-REQ-12.07: an upgrade of the executable while the program runs, between its first hook and
/// its second, leaves the running program its bridges: the upgrade affects new launches. On Linux
/// the running file is replaced at its path, which unlinks it and changes its metadata but not its
/// code; on macOS the path's link is pointed at another program.
#[test]
fn kr_req_12_07_an_upgrade_while_the_program_runs_leaves_it_its_bridges() {
    let shell = Shell::new();
    let hook = shell.placed.forwarder.display().to_string();
    let (program, another) = shells();
    let path = shell.placed.host.root().join("bin").join("upgraded");
    if cfg!(target_os = "linux") {
        // A copy of the program, which Linux runs anywhere, placed by a process of its own.
        kr_ipc::testing::place_program(program, &path);
    } else {
        std::os::unix::fs::symlink(program, &path).expect("the program");
    }
    let second = SESSION_START.replace(THREAD, SECOND_THREAD);
    let again = shell.placed.host.root().join("go-upgraded");
    let again_text = again.display().to_string();
    let answer = shell.establish_for(&path);
    let mut command = shell.launcher(&path, &Shell::answered(), None);
    shell.prepare(
        &mut command,
        Some(&answer),
        "upgraded",
        &[
            ("HOOK", hook.as_str()),
            ("HOOK_EVENT", SESSION_START),
            ("HOOK_EVENT_2", second.as_str()),
            ("AGAIN_AFTER", again_text.as_str()),
            ("LINGER", "1"),
        ],
    );
    let child = command.spawn().expect("the launcher starts");
    let instance = instance_of(&shell.report("upgraded"));
    hooked(&shell, "upgraded");
    assert_eq!(
        selected(&shell, instance).as_deref(),
        Some(THREAD),
        "the first hook is admitted"
    );
    if cfg!(target_os = "linux") {
        let staged = path.with_extension("next");
        kr_ipc::testing::place_program(another, &staged);
        std::fs::rename(&staged, &path).expect("installed over the running one");
    } else {
        retarget(&path, another);
    }
    std::fs::write(&again, "").expect("the second hook may run");
    eventually("the second hook has run", || {
        shell.reports.join("upgraded.hooked2").exists()
    });
    assert_eq!(
        selected(&shell, instance).as_deref(),
        Some(SECOND_THREAD),
        "the running program's second hook is admitted after the upgrade"
    );
    let _ = finish(child);
}

/// A text file reached from the root directory through another mount, where this host has one:
/// Linux's `/proc/version`, on procfs, and on macOS this crate's own manifest when the source tree
/// is on a volume of its own.
fn across_a_mount() -> Option<PathBuf> {
    if cfg!(target_os = "linux") {
        return Some(PathBuf::from("/proc/version"));
    }
    use std::os::unix::fs::MetadataExt as _;
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let root = std::fs::metadata("/").ok()?.dev();
    let file = std::fs::metadata(&manifest).ok()?.dev();
    (root != file).then_some(manifest)
}

/// Performs one reverse read through a grant, as the gateway does for an upstream that asks.
fn read_through(
    files: &Arc<kr_worker::broker::host::HostFiles>,
    path: &Path,
) -> kr_worker::broker::host::Answer {
    let body = serde_json::json!({ "params": { "path": path.display().to_string() } });
    let body = body.as_object().expect("an object");
    match kr_worker::broker::host::Plan::decide(
        body,
        "params",
        kr_protocol::gateway::ReverseOperation::FilesystemRead,
        Some(files),
        EnvironmentId::new(Uuid::from_bytes([4; 16])),
        true,
    ) {
        kr_worker::broker::host::Plan::Perform(performance) => performance.perform().answer,
        kr_worker::broker::host::Plan::Refuse(refusal) => {
            kr_worker::broker::host::Answer::Refused(refusal)
        }
    }
}

/// KR-REQ-12.16: a launch whose connector's installation may read files is granted the directory
/// the shell reported for the invocation, for reading and confined to its own mount. A reverse read
/// inside it runs in the host's environment; one that crosses into another mount is refused; and a
/// launch whose connector may not read files is granted no directory at all.
#[test]
fn kr_req_12_16_a_launch_is_granted_the_directory_it_was_resolved_in_for_reading() {
    let shell = Shell::reading();
    let project = shell.placed.host.root().join("project");
    std::fs::create_dir_all(&project).expect("a project directory");
    std::fs::write(project.join("notes.txt"), "first\nsecond\n").expect("a file in it");
    let answer = shell.establish_in(&project);
    let child = shell.launch_from(&answer, "reading", &[("LINGER", "2")], &project);
    let instance = instance_of(&shell.report("reading"));
    let files = shell
        .broker
        .host_files(instance)
        .expect("the directory it was resolved in is granted");
    assert_eq!(files.access(), kr_worker::broker::host::FileAccess::Read);
    let kr_worker::broker::host::Answer::Result(read) =
        read_through(&files, &project.join("notes.txt"))
    else {
        panic!("a read inside the granted directory runs");
    };
    assert!(read.to_string().contains("first"), "{read}");
    let (status, said) = finish(child);
    assert!(status.success(), "{said}");
    eventually("the grant ends with the instance", || {
        shell.broker.host_files(instance).is_none()
    });

    // A directory whose tree holds another mount: a read of a text file that would cross into it is
    // refused, where this host has such a file.
    if let Some(across) = across_a_mount() {
        let answer = shell.establish_in(Path::new("/"));
        let child = shell.launch_from(&answer, "root", &[("LINGER", "2")], Path::new("/"));
        let instance = instance_of(&shell.report("root"));
        let files = shell
            .broker
            .host_files(instance)
            .expect("the root directory is granted");
        let read = read_through(&files, &across);
        assert!(
            matches!(read, kr_worker::broker::host::Answer::Refused(_)),
            "a read of {} crosses into another mount and is refused: {read:?}",
            across.display()
        );
        let _ = finish(child);
    }

    // A connector whose installation may not read files.
    let plain = Shell::new();
    let answer = plain.establish();
    let child = plain.launch(&answer, "plain", &[("LINGER", "1")]);
    let instance = instance_of(&plain.report("plain"));
    assert!(
        plain.broker.host_files(instance).is_none(),
        "no directory is granted without the grant to read files"
    );
    let _ = finish(child);
}

/// KR-REQ-12.16: the directory a launch is granted is opened off the establish, which the session
/// runs under its own lock. An open that takes its time, as one on a filesystem that has stopped
/// answering does, holds neither the establish nor its answer, and the launch that follows still
/// finds the directory granted.
#[test]
fn kr_req_12_16_a_directory_slow_to_open_does_not_hold_the_establish() {
    let shell = Shell::reading();
    let project = shell.placed.host.root().join("slow");
    std::fs::create_dir_all(&project).expect("a project directory");
    let (arrived, release) = shell.backends.pause_before_opening_the_directory();
    let started = Instant::now();
    let answer = shell.establish_in(&project);
    let took = started.elapsed();
    arrived
        .recv_timeout(Duration::from_secs(5))
        .expect("the directory's open is reached");
    assert!(
        took < Duration::from_secs(1),
        "the establish waited {took:?} for the directory's open"
    );
    release.send(()).expect("the open is let go");
    let child = shell.launch_from(&answer, "slow", &[("LINGER", "2")], &project);
    let instance = instance_of(&shell.report("slow"));
    assert!(
        shell.broker.host_files(instance).is_some(),
        "the launch is granted the directory once it is open"
    );
    let _ = finish(child);
}

/// Sets a directory's permission bits.
fn set_mode(directory: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(directory, std::fs::Permissions::from_mode(mode))
        .expect("the directory's mode is set");
}

/// How many observations one instance's history holds.
fn observed(shell: &Shell, instance: ApplicationInstanceId) -> usize {
    shell
        .broker
        .agent_snapshot(
            &kr_protocol::agent::AgentSnapshotParams {
                subject: kr_worker::broker::subject(session(), instance),
                from_node: kr_protocol::scalars::Nullable::null(),
            },
            &kr_worker::broker::GrantLowerBound {
                from: kr_protocol::ids::StreamCursor::new(0),
            },
            kr_protocol::limits::MAX_CONTROL_FRAME_LEN,
        )
        .map_or(0, |snapshot| snapshot.entries.len())
}

/// KR-REQ-12.07: a launch whose registration cannot be written after its instance was registered
/// gives back what it took, and only that. The invocation runs as typed, an instance registered
/// beside it stays, and a retry of the same invocation is launched, which it could not be if the
/// failed launch still held its instance.
#[test]
fn kr_req_12_07_a_registration_that_cannot_be_written_gives_back_only_its_own() {
    let shell = Shell::new();
    let beside = ApplicationInstanceId::new(Uuid::from_bytes([8; 16]));
    shell
        .broker
        .register_instance(
            beside,
            kr_protocol::broker::IntegrationMode::NativeTerminal,
            None,
            None,
        )
        .expect("an instance beside the launch");
    let answer = shell.establish();
    let directory = Shell::directory(&answer);
    // Read-only: everything the launch reads is there, and its registration cannot be written.
    set_mode(&directory, 0o500);
    let child = shell.launch(&answer, "unwritten", &[]);
    let report = shell.report("unwritten");
    let (status, said) = finish(child);
    set_mode(&directory, 0o700);
    assert!(status.success(), "{said}");
    assert_typed(&report, "a launch whose registration could not be written");
    assert!(
        !Shell::registration(&answer).exists(),
        "nothing was published"
    );
    assert!(
        shell.broker.binding_state(beside).is_ok(),
        "an instance the launch did not take stays"
    );

    let child = shell.launch(&answer, "retried", &[("LINGER", "1")]);
    let report = shell.report("retried");
    assert_eq!(
        report["registered"], "yes",
        "the retry is launched: the failed launch gave its instance back"
    );
    assert!(
        shell.broker.binding_state(instance_of(&report)).is_ok(),
        "under the backend's own instance"
    );
    let _ = finish(child);
    assert!(shell.broker.binding_state(beside).is_ok());
}

/// KR-REQ-11.34: only the launched program's own hook reports its selection. A process the program
/// started, as a nested Claude Code inheriting its variables would be, has its hook admitted,
/// since it descends from the program, and recorded, and its report moves nothing; the program's
/// own report then selects the thread.
#[test]
fn kr_req_11_34_a_nested_process_s_session_start_is_recorded_and_moves_nothing() {
    let shell = Shell::new();
    let hook = shell.placed.forwarder.display().to_string();
    let answer = shell.establish();
    let own = shell.placed.host.root().join("own-hook");
    let own_text = own.display().to_string();
    let child = shell.launch(
        &answer,
        "nested",
        &[
            ("HOOK", hook.as_str()),
            ("HOOK_EVENT", SESSION_START),
            ("NESTED", "1"),
            ("THEN_OWN", own_text.as_str()),
            ("LINGER", "2"),
        ],
    );
    let instance = instance_of(&shell.report("nested"));
    eventually("the nested process's hook has run", || {
        shell.reports.join("nested.nested.hooked").exists()
    });
    // A hook the machine kept from the worker is made again, so a report can be recorded more than
    // once; what is claimed is that it is recorded, and that the program's own comes after it.
    eventually("its report is recorded", || observed(&shell, instance) >= 1);
    let nested = observed(&shell, instance);
    assert_eq!(
        selected(&shell, instance),
        None,
        "a nested process's report moves nothing"
    );
    std::fs::write(&own, "").expect("the program's own hook may run");
    hooked(&shell, "nested");
    eventually("the program's own report selects the thread", || {
        selected(&shell, instance).as_deref() == Some(THREAD)
    });
    assert!(
        observed(&shell, instance) > nested,
        "the program's own report is recorded as well"
    );
    let _ = finish(child);
}

/// KR-REQ-12.07: a session's views hear its agent instances in the order they came and went: a
/// launch once it is committed, a program adopted beside it, and each end, the launch's once its
/// endpoint, credential, registration and launch record are gone.
#[test]
fn kr_req_12_07_a_launch_an_adoption_and_their_ends_reach_a_view_in_order() {
    let shell = Shell::viewed();
    let view = shell.view.as_ref().expect("a view");
    let answer = shell.establish();
    let directory = Shell::directory(&answer);
    let registration = Shell::registration(&answer);
    // The launched program stays until the test has heard the adoption, so that its end cannot come
    // before it however long the adoption takes.
    let released = shell.reports.join("announced.released");
    let released_text = released.display().to_string();
    let child = shell.launch(
        &answer,
        "announced",
        &[("HOLD_UNTIL", released_text.as_str())],
    );
    let launched = instance_of(&shell.report("announced"));

    let started = shell.announcement();
    assert_eq!(started.instance.application_instance_id, launched);
    assert_eq!(
        started.instance.mode,
        kr_protocol::broker::IntegrationMode::NativeBridge
    );
    assert!(!started.instance.ended_at.is_present());
    assert!(started.instance.refusal.as_ref().is_none());
    assert_eq!(
        started.instance.profile_id.as_ref(),
        shell
            .broker
            .profile_of(launched)
            .map(|profile| profile.profile_id)
            .as_ref(),
        "the launch's own profile"
    );

    // A program the root shell ran beside it, which the integration did not launch.
    let mut other = stand_in(&shell.placed);
    let adoptions = kr_worker::broker::adoption::Adoptions::new(
        Arc::clone(&shell.broker),
        EnvironmentId::new(Uuid::from_bytes([4; 16])),
    )
    .with_views(Arc::downgrade(&view.runtime));
    let foreground = kr_worker::broker::adoption::Foreground {
        group: i32::try_from(other.id()).expect("a process identifier"),
        root_shell: kr_ipc::identity::current_process_start_identity().expect("this process"),
        answered: Vec::new(),
        generation: kr_worker::privacy::PrivacyGeneration::INITIAL,
        private: false,
    };
    eventually("the program is adopted", || {
        !adoptions.look(&foreground).is_empty()
    });
    let adopted = shell.announcement();
    assert_eq!(
        adopted.instance.mode,
        kr_protocol::broker::IntegrationMode::NativeTerminal
    );
    assert!(adopted.sequence.get() > started.sequence.get());

    std::fs::write(&released, "").expect("the launched program may end");
    let (status, said) = finish(child);
    assert!(status.success(), "{said}");
    let ended = shell.announcement();
    assert_eq!(ended.instance.application_instance_id, launched);
    assert!(ended.instance.ended_at.is_present(), "the launch's end");
    assert!(ended.sequence.get() > adopted.sequence.get());
    let left: Vec<String> = std::fs::read_dir(&directory)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    assert!(
        left.is_empty() && !registration.exists(),
        "by then its endpoint, credential, registration and launch record are gone: {left:?}"
    );

    let _ = other.kill();
    let _ = other.wait();
    let swept = adoptions.sweep();
    assert_eq!(swept.len(), 1, "the adopted program's end: {swept:?}");
    let adopted_ended = shell.announcement();
    assert_eq!(
        adopted_ended.instance.application_instance_id,
        adopted.instance.application_instance_id
    );
    assert!(adopted_ended.instance.ended_at.is_present());
    assert!(adopted_ended.sequence.get() > ended.sequence.get());
    assert!(
        view.runtime
            .session()
            .agent_instances()
            .instances
            .is_empty(),
        "the session lists no instance once both have ended"
    );
}

/// KR-REQ-12.07, KR-REQ-05.09: when a launched program's bridge is refused for what its process
/// executes, the session's views are told why, once, and the reason stands in the instance's
/// announcements until its end.
#[test]
fn kr_req_12_07_a_refused_bridge_is_announced_with_its_reason() {
    let shell = Shell::viewed();
    let hook = shell.placed.forwarder.display().to_string();
    let (_, another) = shells();
    let second = SESSION_START.replace(THREAD, SECOND_THREAD);
    let then_exec = another.display().to_string();
    let answer = shell.establish();
    let child = shell.launch(
        &answer,
        "refused",
        &[
            ("HOOK", hook.as_str()),
            ("HOOK_EVENT", SESSION_START),
            ("HOOK_EVENT_2", second.as_str()),
            ("THEN_EXEC", then_exec.as_str()),
        ],
    );
    let instance = instance_of(&shell.report("refused"));
    let started = shell.announcement();
    assert_eq!(started.instance.application_instance_id, instance);
    assert!(
        started.instance.refusal.as_ref().is_none(),
        "nothing is refused yet"
    );
    eventually("the other program's hook has run", || {
        shell.reports.join("refused.hooked2").exists()
    });
    let refused = shell.announcement();
    assert_eq!(refused.instance.application_instance_id, instance);
    assert!(!refused.instance.ended_at.is_present());
    let why = refused
        .instance
        .refusal
        .as_ref()
        .expect("the views are told why its bridges are refused")
        .clone();
    assert!(refused.sequence.get() > started.sequence.get());
    let _ = finish(child);
    let ended = shell.announcement();
    assert!(ended.instance.ended_at.is_present(), "then its end");
    assert_eq!(
        ended.instance.refusal.as_ref(),
        Some(&why),
        "the refusal stands to the end"
    );
}

/// KR-REQ-11.17: a program whose channel relayed an approval, and which then execs other code, has
/// the evidence withdrawn when its next bridge is refused: the join from the refused bridge to the
/// broker is the product's own.
///
/// The program's channel is served from the program's own launch, so the approval it relays is
/// recorded as evidence by the product's writer. The record is read after the other program's
/// hook has been refused, and the other program stays until the record has been read.
#[test]
fn kr_req_11_17_a_program_that_execs_other_code_has_its_evidence_withdrawn() {
    let shell = Shell::qualified();
    let hook = shell.placed.forwarder.display().to_string();
    let (_, another) = shells();
    let second = SESSION_START.replace(THREAD, SECOND_THREAD);
    let then_exec = another.display().to_string();
    let root = shell.placed.host.root().to_path_buf();
    let exec_after = root.join("go-exec").display().to_string();
    let then_hold = root.join("hold-exec").display().to_string();
    let channel_end = root.join("end-channel").display().to_string();
    let mut env = vec![
        ("HOOK", hook),
        ("HOOK_EVENT", SESSION_START.to_owned()),
        ("HOOK_EVENT_2", second),
        ("THEN_EXEC", then_exec),
        ("EXEC_AFTER", exec_after.clone()),
        ("THEN_HOLD", then_hold.clone()),
        ("CHANNEL_END", channel_end.clone()),
    ];
    env.extend(channel_variables());
    let env: Vec<(&str, &str)> = env
        .iter()
        .map(|(name, value)| (*name, value.as_str()))
        .collect();
    let answer = shell.establish();
    let child = shell.launch(&answer, "withdrawn", &env);
    let instance = instance_of(&shell.report("withdrawn"));
    hooked(&shell, "withdrawn");
    assert_eq!(
        selected(&shell, instance).as_deref(),
        Some(THREAD),
        "the program's own hook is admitted"
    );
    eventually(
        "the channel's relayed approval is recorded as evidence",
        || approval_record(&shell, instance).is_some_and(|record| record.state.is_usable()),
    );
    let before = approval_record(&shell, instance).expect("the evidence is held");
    assert_eq!(
        before.state,
        kr_protocol::broker::InstanceCapabilityState::QualifiedAvailable
    );
    assert_eq!(
        before.source,
        kr_protocol::broker::InstanceEvidenceSource::LiveBinding
    );
    assert_eq!(before.identity.binary_digest.0, Some(program_digest()));

    std::fs::write(&exec_after, "").expect("the program may exec");
    eventually("the other program's hook has run", || {
        shell.reports.join("withdrawn.hooked2").exists()
    });
    let after = approval_record(&shell, instance).expect("the record is still held");
    assert_eq!(
        after.state,
        kr_protocol::broker::InstanceCapabilityState::NotTested,
        "the evidence the program's channel gave is withdrawn when its next bridge is refused"
    );
    assert_eq!(
        after.source,
        kr_protocol::broker::InstanceEvidenceSource::HostProbe
    );
    assert!(
        after
            .disabled_reason
            .0
            .as_deref()
            .is_some_and(|reason| reason.starts_with(
                "the host cannot confirm that the program still runs the code it checked"
            )),
        "the record says why: {:?}",
        after.disabled_reason
    );
    assert_eq!(
        after.revision.get(),
        before.revision.get() + 1,
        "the withdrawal is the next revision of the record"
    );
    std::fs::write(&then_hold, "").expect("the other program may end");
    std::fs::write(&channel_end, "").expect("the channel may end");
    let _ = finish(child);
}

/// A launched program whose channel relayed an approval, with the record the product's channel
/// writer made for it. The program stays until [`Launched::release`].
struct Launched {
    child: std::process::Child,
    instance: ApplicationInstanceId,
    record: kr_protocol::broker::InstanceCapabilityRecord,
    hold: PathBuf,
    channel_end: PathBuf,
}

impl Launched {
    /// Lets the program and its channel end.
    fn release(self) {
        std::fs::write(&self.hold, "").expect("the program may end");
        std::fs::write(&self.channel_end, "").expect("the channel may end");
        let _ = finish(self.child);
    }
}

/// Launches the program the shell's connector qualifies, has its channel relay an approval, and
/// reads the record the writer made once it stands. It holds no case's assertion: each case reads
/// what it is about from the record.
fn launched_with_evidence(shell: &Shell, name: &str) -> Launched {
    let hook = shell.placed.forwarder.display().to_string();
    let root = shell.placed.host.root().to_path_buf();
    let hold = root.join(format!("hold-{name}"));
    let channel_end = root.join(format!("end-channel-{name}"));
    let mut env = vec![
        ("HOOK", hook),
        ("HOOK_EVENT", SESSION_START.to_owned()),
        ("HOLD_UNTIL", hold.display().to_string()),
        ("CHANNEL_END", channel_end.display().to_string()),
    ];
    env.extend(channel_variables());
    let env: Vec<(&str, &str)> = env
        .iter()
        .map(|(variable, value)| (*variable, value.as_str()))
        .collect();
    let answer = shell.establish();
    let child = shell.launch(&answer, name, &env);
    let instance = instance_of(&shell.report(name));
    hooked(shell, name);
    eventually(
        "the channel's relayed approval is recorded as evidence",
        || approval_record(shell, instance).is_some_and(|record| record.state.is_usable()),
    );
    let record = approval_record(shell, instance).expect("the evidence is held");
    Launched {
        child,
        instance,
        record,
        hold,
        channel_end,
    }
}

/// KR-REQ-11.17, the schema: the record the channel's writer makes for a launched program names the
/// version a signed record gives the program's digest, which is the version the launch read once,
/// when it started. The evidence is about the protocol the program was qualified at, and nothing
/// reads another version while the program lives.
#[test]
fn kr_req_11_17_a_launched_programs_record_names_the_version_its_digest_was_qualified_at() {
    let shell = Shell::qualified();
    let launched = launched_with_evidence(&shell, "schema");
    assert_eq!(
        launched
            .record
            .identity
            .schema_version
            .0
            .as_ref()
            .map(|version| version.0.as_str()),
        Some(fixture::QUALIFIED_VERSION),
        "the record names the version the launch read"
    );
    launched.release();
}

/// KR-REQ-11.17, the launch profile: the record the channel's writer makes for a launched program
/// names the profile the instance was launched under, the one the broker holds for it, and an
/// instance has one launch.
#[test]
fn kr_req_11_17_a_launched_programs_record_names_the_profile_it_was_launched_under() {
    let shell = Shell::qualified();
    let launched = launched_with_evidence(&shell, "profile");
    let profile = shell
        .broker
        .profile_of(launched.instance)
        .expect("the instance's launch profile is held");
    assert_eq!(
        launched.record.identity.profile_id.0.as_ref(),
        Some(&profile.profile_id),
        "the record names the profile the instance was launched under"
    );
    launched.release();
}

/// KR-REQ-11.17, the desktop generation: a session that closes ends the instances it launched, and
/// the broker forgets the evidence they held. The session here is headless, so no login is lost and
/// the reason given does not change the close; the lost login that closes a desktop-bound session
/// with this reason is held by `kr-worker/tests/desktop.rs`. The evidence is what the product's
/// writer recorded for a real launch, read before the close and found gone after it.
#[test]
fn kr_req_11_17_a_session_that_closes_leaves_the_broker_no_evidence_of_its_launches() {
    let shell = Shell::qualified_viewed();
    let view = shell.view.as_ref().expect("a view");
    let launched = launched_with_evidence(&shell, "login");
    assert!(
        launched.record.state.is_usable(),
        "the evidence stands before the close"
    );

    let _ = view
        .runtime
        .session()
        .begin_close(kr_protocol::session::ClosureReason::DesktopLost);
    assert!(
        shell
            .broker
            .capabilities(launched.instance)
            .records
            .is_empty(),
        "the close ended the instance, and the broker forgot its evidence"
    );
    launched.release();
}

/// KR-REQ-11.17: an installed upgrade of the executable while the program runs leaves the evidence
/// of the running program as it was, on Linux and on macOS: the running process keeps the identity
/// it was pinned to, so no bridge of it is refused and nothing is withdrawn.
///
/// The second hook is a notification, which selects no thread, so a record that stays as it was
/// stays because nothing was refused and not because nothing was asked. On Linux the running file
/// is replaced at its path; on macOS the path's link is pointed at another program.
#[test]
fn kr_req_11_17_an_installed_upgrade_spares_the_evidence_of_a_running_pinned_program() {
    let shell = Shell::qualified_viewed();
    let hook = shell.placed.forwarder.display().to_string();
    let (program, another) = shells();
    let path = shell.placed.host.root().join("bin").join("upgraded");
    if cfg!(target_os = "linux") {
        kr_ipc::testing::place_program(program, &path);
    } else {
        std::os::unix::fs::symlink(program, &path).expect("the program");
    }
    let notification = serde_json::json!({
        "session_id": THREAD,
        "hook_event_name": "Notification",
        "message": "Claude needs your permission",
        "title": "Permission needed",
        "notification_type": "permission_prompt",
    })
    .to_string();
    let root = shell.placed.host.root().to_path_buf();
    let again = root.join("go-upgraded").display().to_string();
    let hold = root.join("hold-upgraded").display().to_string();
    let channel_end = root.join("end-channel").display().to_string();
    let mut env = vec![
        ("HOOK", hook),
        ("HOOK_EVENT", SESSION_START.to_owned()),
        ("HOOK_EVENT_2", notification),
        ("AGAIN_AFTER", again.clone()),
        ("HOLD_UNTIL", hold.clone()),
        ("CHANNEL_END", channel_end.clone()),
    ];
    env.extend(channel_variables());
    let env: Vec<(&str, &str)> = env
        .iter()
        .map(|(name, value)| (*name, value.as_str()))
        .collect();
    let answer = shell.establish_for(&path);
    let mut command = shell.launcher(&path, &Shell::answered(), None);
    shell.prepare(&mut command, Some(&answer), "spared", &env);
    let child = command.spawn().expect("the launcher starts");
    let instance = instance_of(&shell.report("spared"));
    let started = shell.announcement();
    assert_eq!(started.instance.application_instance_id, instance);
    hooked(&shell, "spared");
    assert_eq!(
        selected(&shell, instance).as_deref(),
        Some(THREAD),
        "the first hook is admitted"
    );
    eventually(
        "the channel's relayed approval is recorded as evidence",
        || approval_record(&shell, instance).is_some_and(|record| record.state.is_usable()),
    );
    let before = approval_record(&shell, instance).expect("the evidence is held");

    if cfg!(target_os = "linux") {
        let staged = path.with_extension("next");
        kr_ipc::testing::place_program(another, &staged);
        std::fs::rename(&staged, &path).expect("installed over the running one");
    } else {
        retarget(&path, another);
    }
    std::fs::write(&again, "").expect("the second hook may run");
    eventually("the second hook has run", || {
        shell.reports.join("spared.hooked2").exists()
    });
    assert_eq!(
        approval_record(&shell, instance).as_ref(),
        Some(&before),
        "an installed upgrade leaves the running program's evidence exactly as it was"
    );
    std::fs::write(&hold, "").expect("the program may end");
    std::fs::write(&channel_end, "").expect("the channel may end");
    let _ = finish(child);
    let ended = shell.announcement();
    assert!(
        ended.instance.ended_at.is_present(),
        "the last announcement is the instance's end"
    );
    assert!(
        ended.instance.refusal.as_ref().is_none(),
        "no bridge of the running program was refused"
    );
}

/// KR-REQ-12.16: the directory a launch is granted is the one its program runs in. A directory
/// moved away and replaced at its path before the grant's directory is opened is not granted:
/// what was opened is not where the launched process works.
#[test]
fn kr_req_12_16_a_directory_replaced_before_it_is_opened_is_not_granted() {
    let shell = Shell::reading();
    let project = shell.placed.host.root().join("replaced");
    std::fs::create_dir_all(&project).expect("a project directory");
    let (arrived, release) = shell.backends.pause_before_opening_the_directory();
    let answer = shell.establish_in(&project);
    arrived
        .recv_timeout(Duration::from_secs(5))
        .expect("the directory's open is reached");
    // The launcher starts in the directory, as the shell's child would, and the directory is then
    // moved away and another made at its path, before the open.
    let child = shell.launch_from(&answer, "replaced", &[("LINGER", "2")], &project);
    std::fs::rename(&project, shell.placed.host.root().join("moved"))
        .expect("the directory is moved away");
    std::fs::create_dir(&project).expect("another directory at its path");
    release.send(()).expect("the open is let go");
    let instance = instance_of(&shell.report("replaced"));
    assert!(
        shell.broker.binding_state(instance).is_ok(),
        "the launch went ahead"
    );
    assert!(
        shell.broker.host_files(instance).is_none(),
        "the directory opened is not the one the program runs in, so none is granted"
    );
    let _ = finish(child);
}

/// KR-REQ-12.07, KR-REQ-12.16: a session that closes ends the instances of the programs it is
/// ending and tells its views so while they are attached: the launch's instance and its grant end,
/// and the session lists nothing. Its program's own exit, later, announces nothing more.
#[test]
fn kr_req_12_07_a_session_that_closes_ends_its_launches_and_tells_its_views() {
    let shell = Shell::with_source(fixture::reading, true);
    let view = shell.view.as_ref().expect("a view");
    let project = shell.placed.host.root().join("closing");
    std::fs::create_dir_all(&project).expect("a project directory");
    let answer = shell.establish_in(&project);
    let child = shell.launch_from(&answer, "closing", &[("LINGER", "3")], &project);
    let instance = instance_of(&shell.report("closing"));
    let started = shell.announcement();
    assert_eq!(started.instance.application_instance_id, instance);
    assert!(shell.broker.host_files(instance).is_some(), "granted");

    let _ = view
        .runtime
        .session()
        .begin_close(kr_protocol::session::ClosureReason::CloseRequested);
    let ended = shell.announcement();
    assert_eq!(ended.instance.application_instance_id, instance);
    assert!(ended.instance.ended_at.is_present(), "the end is announced");
    assert!(ended.sequence.get() > started.sequence.get());
    assert!(
        shell.broker.binding_state(instance).is_err(),
        "the instance ended with its session"
    );
    assert!(
        shell.broker.host_files(instance).is_none(),
        "and its grant with it"
    );
    assert!(
        view.runtime
            .session()
            .agent_instances()
            .instances
            .is_empty(),
        "the session lists nothing it is ending"
    );

    let (status, said) = finish(child);
    assert!(status.success(), "{said}");
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(
        view.runtime.session().agent_instances().sequence.get(),
        ended.sequence.get(),
        "the program's own exit announces nothing more"
    );
}

/// KR-REQ-12.07, KR-REQ-12.16: a session that closes leaves no instance of its launches behind,
/// whatever stage a launch had reached: one committed and not yet confirmed to its launcher, and
/// one admitted and not yet going. Each backend is retired before its instance is ended, so no
/// commit can follow the close, and nothing the close finds decides whether the instance ends.
#[test]
fn kr_req_12_07_a_session_that_closes_mid_launch_leaves_no_instance() {
    // Committed, and paused before the launcher is told.
    let shell = Shell::with_source(fixture::reading, true);
    let view = shell.view.as_ref().expect("a view");
    let project = shell.placed.host.root().join("committed");
    std::fs::create_dir_all(&project).expect("a project directory");
    let (arrived, release) = shell.backends.pause_before_confirming();
    let answer = shell.establish_in(&project);
    let child = shell.launch_from(&answer, "committed", &[], &project);
    shell
        .runtime
        .block_on(async { tokio::time::timeout(LIVENESS, arrived).await })
        .expect("the launch is committed")
        .expect("and paused before the launcher is told");
    let instance = Shell::registered_instance(&answer);
    assert!(shell.broker.binding_state(instance).is_ok());
    let _ = view
        .runtime
        .session()
        .begin_close(kr_protocol::session::ClosureReason::CloseRequested);
    assert!(
        shell.broker.binding_state(instance).is_err(),
        "the committed launch's instance ends with its session"
    );
    assert!(shell.broker.host_files(instance).is_none(), "and its grant");
    assert!(
        view.runtime
            .session()
            .agent_instances()
            .instances
            .is_empty(),
        "and the session lists nothing"
    );
    let _ = release.send(());
    let _ = finish(child);
    assert_typed(
        &shell.report("committed"),
        "a launch whose session closed before it was confirmed",
    );

    // Admitted, and holding before it says it is going.
    let shell = Shell::with_source(fixture::reading, true);
    let view = shell.view.as_ref().expect("a view");
    let answer = shell.establish();
    let registration = Shell::registration(&answer);
    let mut held = shell.launcher(&shell.executable, &Shell::answered(), Some(3000));
    shell.prepare(&mut held, Some(&answer), "admitted", &[]);
    let held = held.spawn().expect("the launcher starts");
    eventually("the launch is admitted", || registration.exists());
    let instance = Shell::registered_instance(&answer);
    let _ = view
        .runtime
        .session()
        .begin_close(kr_protocol::session::ClosureReason::CloseRequested);
    assert!(
        shell.broker.binding_state(instance).is_err(),
        "an admitted launch's instance ends with its session too"
    );
    assert!(
        view.runtime
            .session()
            .agent_instances()
            .instances
            .is_empty()
    );
    let _ = finish(held);
    assert_typed(
        &shell.report("admitted"),
        "a launch whose session closed before it went",
    );
}

/// KR-REQ-12.07, KR-REQ-12.16: a launch that commits after its session has started to close, and
/// before the close retires its backend, ends with the session too: the close reads nothing of the
/// launch before the retirement, so whatever the launch did in between, its instance and its grant
/// end, and its launcher, never told, runs what was typed. Each step waits at a pause the test lets
/// go of, so the order is the same on any machine: the launch going and not committed, the close
/// started, the commit, and then the retirement.
#[test]
fn kr_req_12_07_a_launch_committed_while_its_session_closes_leaves_no_instance() {
    let shell = Shell::reading();
    let project = shell.placed.host.root().join("raced");
    std::fs::create_dir_all(&project).expect("a project directory");
    let answer = shell.establish_in(&project);
    let (going, commit) = shell.backends.pause_before_committing();
    let (retiring, go_on) = shell.backends.pause_before_retiring();
    let (mut committed, confirm) = shell.backends.pause_before_confirming();
    // The program runs only once the test is done, whichever route its launcher takes, so the
    // process the instance names is there throughout.
    let done = shell.placed.host.root().join("raced.done");
    let mut held = shell.launcher_until(&shell.executable, &Shell::answered(), &done);
    shell.prepare(&mut held, Some(&answer), "raced", &[]);
    held.current_dir(&project);
    let mut held = held.spawn().expect("the launcher starts");

    // The launch says it is going, and waits before it is committed.
    shell
        .runtime
        .block_on(async { tokio::time::timeout(LIVENESS, going).await })
        .expect("the launch says it is going")
        .expect("and waits before it is committed");
    let instance = Shell::registered_instance(&answer);
    assert!(
        matches!(
            shell.backends.state_of(instance),
            Some(BackendState::Launching)
        ),
        "the launch is going and not committed"
    );

    // The session starts to close, and the close waits before it retires the backend.
    let backends = Arc::clone(&shell.backends);
    let closing = std::thread::spawn(move || backends.close());
    retiring
        .recv_timeout(LIVENESS)
        .expect("the close reaches the backend");
    assert!(
        shell.backends.state_of(instance).is_none(),
        "the close has taken the session's backends"
    );
    assert!(
        matches!(
            committed.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ),
        "nothing committed before the close started"
    );

    // The launch commits in between.
    commit.send(()).expect("the launch commits");
    shell.at_the_confirmation(committed);
    assert!(shell.broker.binding_state(instance).is_ok(), "committed");

    // The close retires the backend, and ends what the launch committed.
    go_on.send(()).expect("the close goes on");
    let _ = closing.join().expect("the close finishes");
    assert!(
        shell.broker.binding_state(instance).is_err(),
        "a launch that committed while its session closed ends with it"
    );
    assert!(
        shell.broker.host_files(instance).is_none(),
        "and so does its grant"
    );
    let _ = confirm.send(());
    std::fs::write(&done, "").expect("the program may run");
    assert_typed(
        &shell.report_from("raced", &mut held),
        "a launch committed while its session closed",
    );
    let _ = finish(held);
}
