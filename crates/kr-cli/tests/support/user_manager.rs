//! A user service manager of a test's own, and the bounded commands a test's teardown runs.
//!
//! Included by the suites that have a daemon started through the user's service manager. Each of
//! them has the `teardown` module of the controller's tests at its root, which this uses.

// Each suite compiles this module on its own and uses the part of it that it needs, so a helper
// the other suite uses is dead code from this one's point of view.
#![allow(dead_code)]

#[cfg(target_os = "linux")]
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::process::Child;
use std::process::{Command, Output, Stdio};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

/// How long the streams of a command that has ended are given to reach their end, and how long a
/// daemon is given to end once its lifeline has closed.
pub const STREAMS_DEADLINE: Duration = Duration::from_secs(10);

/// How long one call to a service manager in a test's teardown may take.
pub const TEARDOWN_BOUND: Duration = Duration::from_secs(60);

/// Set where the service-start tests must run: a host with no user service manager then fails
/// them, rather than saying why they did not run.
pub const REQUIRE_SERVICE_MANAGER: &str = "KR_REQUIRE_SERVICE_MANAGER";

/// Says why a service-start test did not run, or fails it where it has to run. The line is the one
/// every stood-down case writes, which a plain run shows without the output of passing cases.
pub fn not_tested_here(why: &str) {
    assert!(
        std::env::var_os(REQUIRE_SERVICE_MANAGER).is_none(),
        "{REQUIRE_SERVICE_MANAGER} is set and the service start cannot be tested here: {why}"
    );
    kr_ipc::testing::stand_down(&format!("the service start is not tested here: {why}"));
}

/// How long a user manager of a test's own is given to come up.
#[cfg(target_os = "linux")]
const COMES_UP: Duration = Duration::from_secs(120);

/// Starts one process at a time: the turn [`spawning`] and [`bounded`] take.
static SPAWNING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// How long [`spawning`] waits for its turn: longer than any start takes, so that only a start
/// that never gives the turn up fails it.
const TURN_BOUND: Duration = Duration::from_secs(120);

/// Starts one process at a time, waiting for its turn for at most [`TURN_BOUND`] and failing the
/// test when it is not given it.
///
/// A pipe is made and only then marked to close when a program is started, and on macOS those are
/// two steps. A process another test's thread starts in between inherits both ends, and a `kr`
/// that inherits them hands them on to the daemon it starts, which outlives it: the pipe then
/// never reaches its end, and the command that made it looks as if it had left something holding
/// its output. Starting one process at a time closes that window for every pipe made through it.
pub fn spawning<T>(start: impl FnOnce() -> T) -> T {
    spawning_before(Instant::now() + TURN_BOUND, start).unwrap_or_else(|why| panic!("{why}"))
}

/// Takes the turn and runs `start`, as [`spawning`] does, but gives up the turn it is waiting for at
/// `deadline` and says so. [`spawning`] calls it with [`TURN_BOUND`] and [`bounded`] with the bound
/// it was given.
fn spawning_before<T>(deadline: Instant, start: impl FnOnce() -> T) -> Result<T, String> {
    loop {
        match SPAWNING.try_lock() {
            Ok(_one_at_a_time) => return Ok(start()),
            Err(std::sync::TryLockError::Poisoned(poisoned)) => {
                let _one_at_a_time = poisoned.into_inner();
                return Ok(start());
            }
            Err(std::sync::TryLockError::WouldBlock) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(std::sync::TryLockError::WouldBlock) => {
                return Err(
                    "another start of a process held the turn until the time was up".into(),
                );
            }
        }
    }
}

/// Reads a stream to its end on a thread of its own, and sends what it read. Says why when the
/// thread could not be started, which a caller that must not panic needs to know.
pub fn read_aside(
    mut stream: impl std::io::Read + Send + 'static,
) -> std::io::Result<Receiver<Vec<u8>>> {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::Builder::new().spawn(move || {
        let mut bytes = Vec::new();
        let _ = stream.read_to_end(&mut bytes);
        let _ = sender.send(bytes);
    })?;
    Ok(receiver)
}

/// How long a child that was asked to end is given before it is ended without being asked.
const ASKED_TO_END_FOR: Duration = Duration::from_secs(5);

/// Ends one of this test's own children that it has not collected, and collects it within
/// [`TEARDOWN_BOUND`]. Returns what of that failed, as text to add to a reason, or nothing.
///
/// The child is asked to end first and given [`ASKED_TO_END_FOR`] to do so. A program that is
/// killed outright cannot clean up after itself: an image build that is, leaves the program its
/// step was running, which goes on after the build that wanted it. The request is a signal sent
/// from this process, so it takes no turn to start a program and waits for nothing.
pub fn end_and_collect(child: &mut std::process::Child) -> String {
    end_and_collect_asking_for(child, ASKED_TO_END_FOR)
}

/// [`end_and_collect`], giving the child `asked_for` to end when it is asked.
pub fn end_and_collect_asking_for(child: &mut std::process::Child, asked_for: Duration) -> String {
    let asked = i32::try_from(child.id())
        .ok()
        .and_then(rustix::process::Pid::from_raw)
        .map(|pid| rustix::process::kill_process(pid, rustix::process::Signal::TERM));
    let begun = Instant::now();
    if matches!(asked, Some(Ok(()))) {
        while matches!(child.try_wait(), Ok(None)) && begun.elapsed() < asked_for {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    kill_and_collect(child)
}

/// Kills one of this test's own children that it has not collected, if it is still running, and
/// collects it within [`TEARDOWN_BOUND`], where a wait for it would hold the case for as long as a
/// child that does not go (one stuck in the kernel) stays. The bound is long because a process
/// that is waiting on a disk that a stall has held is let go late, and a passing case must not fail
/// for a child it is only slow to collect. Returns what of that failed, as text to add to a reason,
/// or nothing.
pub fn kill_and_collect(child: &mut std::process::Child) -> String {
    let mut failed = String::new();
    if matches!(child.try_wait(), Ok(None))
        && let Err(error) = child.kill()
    {
        failed.push_str(&format!("; ending it failed: {error}"));
    }
    let begun = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return failed,
            Ok(None) if begun.elapsed() < TEARDOWN_BOUND => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(None) => {
                failed.push_str(&format!(
                    "; it was still running {TEARDOWN_BOUND:?} after it was ended"
                ));
                return failed;
            }
            Err(error) => {
                failed.push_str(&format!("; collecting it failed: {error}"));
                return failed;
            }
        }
    }
}

/// Whether what `systemctl --user` printed says that this machine has no user service manager to
/// ask: no bus to reach it by (no session, no runtime directory, nothing at the socket, a refused
/// connection, no medium), or no systemd as the init system at all. A bus that timed out, a
/// property that could not be read and every other failure say nothing of the kind: a manager is
/// there, and a case that needs it has to run. The cause is read on the line that says the
/// connection failed, since another line of the same output may say something else of its own.
pub fn says_there_is_no_user_manager(stderr: &str) -> bool {
    stderr.contains("System has not been booted with systemd")
        || stderr.contains("$DBUS_SESSION_BUS_ADDRESS and $XDG_RUNTIME_DIR not defined")
        || stderr.lines().any(|line| {
            line.contains("Failed to connect to")
                && [
                    "No such file or directory",
                    "No medium found",
                    "Connection refused",
                    "Host is down",
                ]
                .iter()
                .any(|words| line.contains(words))
        })
}

/// Runs a command to its end within `bound`, ending and collecting it when it has not ended.
///
/// For teardown, which must not panic: every failure is returned as what it was, and none waits
/// without an end. The bound counts from the call, so the wait for the turn to start a process
/// and the run itself are inside it. Beyond it, a call that did not end is given
/// [`ASKED_TO_END_FOR`] to end when asked and [`TEARDOWN_BOUND`] to be collected, and what it
/// printed is given [`STREAMS_DEADLINE`] to reach its end. A call that ended while something it
/// started still holds its output is a failure, and names the call.
pub fn bounded(command: Command, bound: Duration) -> Result<Output, String> {
    bounded_within(command, bound, STREAMS_DEADLINE)
}

/// [`bounded`], giving what the call printed `streams_within` to reach its end where it ended.
pub fn bounded_within(
    mut command: Command,
    bound: Duration,
    streams_within: Duration,
) -> Result<Output, String> {
    let what = format!("{command:?}");
    let begun = Instant::now();
    let mut child = spawning_before(begun + bound, || {
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
    })
    .map_err(|why| format!("{what} could not be started within {bound:?}: {why}"))?
    .map_err(|error| format!("{what} could not be started: {error}"))?;
    let streams = child
        .stdout
        .take()
        .map(read_aside)
        .transpose()
        .and_then(|stdout| Ok((stdout, child.stderr.take().map(read_aside).transpose()?)));
    let (stdout, stderr) = match streams {
        Ok(streams) => streams,
        Err(error) => {
            let failed = end_and_collect(&mut child);
            return Err(format!(
                "{what} was ended because a thread to read its output could not be started: \
                 {error}{failed}"
            ));
        }
    };
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if begun.elapsed() < bound => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) | Err(_) => {
                // This test's own child, not collected yet, so the number is still its.
                let failed = end_and_collect(&mut child);
                return Err(format!("{what} did not end within {bound:?}{failed}"));
            }
        }
    };
    let until = Instant::now() + streams_within;
    let collect = |stream: Option<Receiver<Vec<u8>>>| match stream {
        None => Ok(Vec::new()),
        Some(stream) => stream
            .recv_timeout(until.saturating_duration_since(Instant::now()))
            .map_err(|_| {
                format!(
                    "{what} ended, and something it started still holds its output after \
                     {streams_within:?}"
                )
            }),
    };
    let stdout = collect(stdout)?;
    let stderr = collect(stderr)?;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

/// A user service manager of a test's own: a second `systemd --user`, run in a scope of the user
/// manager of whoever runs the tests, with that scope's cgroup delegated to it.
///
/// Its home is the test's own, so it reads unit files from there, and its runtime directory is its
/// own, so `systemctl --user` reaches it through `XDG_RUNTIME_DIR` and nothing else. It starts
/// nothing by itself: its default target has no dependencies. Ending the scope ends every process
/// in it, the manager and whatever the manager started, workers included, which is how a test's
/// teardown ends it. Where that cannot be established, the test's tree and the manager's runtime
/// directory are both kept.
#[cfg(target_os = "linux")]
pub struct UserManager {
    /// The scope it runs in.
    scope: String,
    /// The manager, which `systemd-run` became: this test process's own child.
    process: Option<Child>,
    /// Its runtime directory, outside the test's tree.
    pub runtime: PathBuf,
    /// What keeps the test's tree when this manager's scope cannot be established as ended.
    holder: crate::teardown::Holder,
}

#[cfg(target_os = "linux")]
impl UserManager {
    /// Starts a manager whose home is `home`, or says why this machine has no user service manager
    /// to start one in. Any other failure fails the case.
    pub fn start(home: &Path, holder: crate::teardown::Holder) -> Result<Self, String> {
        Self::start_within(home, holder, TEARDOWN_BOUND)
    }

    /// [`UserManager::start`], giving the question that asks the machine's own manager who it is
    /// `probe_bound` to be answered in, the wait for the turn to start a process included.
    ///
    /// Only a machine with no user service manager is a reason not to test: no systemd to run one
    /// with, no `systemctl`, or a manager of its own that says it is not there. A call that did not
    /// end, a manager that did not come up and every other failure of the start fail the case, with
    /// what happened, where an error returned would read as a machine that cannot run the test and
    /// pass the case without running it.
    pub fn start_within(
        home: &Path,
        holder: crate::teardown::Holder,
        probe_bound: Duration,
    ) -> Result<Self, String> {
        use std::os::unix::fs::PermissionsExt as _;

        let program = ["/usr/lib/systemd/systemd", "/lib/systemd/systemd"]
            .into_iter()
            .map(PathBuf::from)
            .find(|candidate| candidate.is_file())
            .ok_or("this host has no systemd to run a user manager with")?;
        let present = std::env::var_os("PATH").is_some_and(|path| {
            std::env::split_paths(&path).any(|directory| directory.join("systemctl").is_file())
        });
        if !present {
            return Err("this host has no systemctl to ask a user manager anything with".into());
        }
        let mut asked = Command::new("systemctl");
        // Its words are read, and the words of a machine in another language are not the ones the
        // list holds.
        asked
            .args(["--user", "show", "--property=Version", "--value"])
            .env("LC_ALL", "C");
        let answered = bounded(asked, probe_bound).unwrap_or_else(|why| {
            panic!("the machine's own user service manager was asked who it is: {why}")
        });
        if !answered.status.success() {
            let said = String::from_utf8_lossy(&answered.stderr);
            // A `systemctl` that was ended by a signal, or that failed without saying that no
            // manager is there (a bus that timed out, a read of the manager's properties that
            // failed), has not shown that this machine has no manager: that fails the case.
            assert!(
                answered.status.code().is_some() && says_there_is_no_user_manager(&said),
                "the machine's own user service manager was asked who it is and failed, without \
                 saying that none is there: {} {}",
                answered.status,
                said.trim()
            );
            return Err(format!(
                "no user manager answers for whoever runs these tests, so there is no scope to run \
                 a manager of the test's own in: {}",
                said.trim()
            ));
        }
        let units = home.join(".config/systemd/user");
        // The product refuses a group-writable unit folder; the run's file mode mask is not the case's.
        kr_ipc::paths::create_dir_all_owner_only(&units)
            .expect("a directory for the manager's units");
        std::fs::write(
            units.join("kr-test-idle.target"),
            "[Unit]\nDescription=Nothing, so that this manager starts only what a test asks for\n\
             DefaultDependencies=no\n",
        )
        .expect("the idle target");
        let runtime =
            std::env::temp_dir().join(format!("krm-{}", &kr_ipc::new_uuid().to_string()[..8]));
        std::fs::create_dir(&runtime).expect("the manager's runtime directory");
        std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o700))
            .expect("a private runtime directory");
        let log = std::fs::File::create(runtime.join("manager.log")).expect("the manager's log");
        let scope = format!("kr-test-manager-{}.scope", kr_ipc::new_uuid());
        let process = spawning(|| {
            let mut command = Command::new("systemd-run");
            command
                .args(["--user", "--scope", "--quiet", "--property=Delegate=yes"])
                .arg(format!("--unit={scope}"))
                .args(["--", "env", "-i"])
                .arg(format!("HOME={}", home.display()))
                .arg(format!("XDG_RUNTIME_DIR={}", runtime.display()))
                .arg("PATH=/usr/bin:/bin");
            command
                .arg(&program)
                .args([
                    "--user",
                    "--unit=kr-test-idle.target",
                    "--log-target=console",
                ])
                .stdin(Stdio::null())
                .stdout(log.try_clone().expect("the log twice"))
                .stderr(log)
                .spawn()
        })
        .unwrap_or_else(|error| panic!("systemd-run could not be started: {error}"));
        let mut manager = Self {
            scope,
            process: Some(process),
            runtime,
            holder,
        };
        let begun = Instant::now();
        loop {
            let mut asked = manager.systemctl(&["show", "--property=Version", "--value"]);
            asked.env_remove("DBUS_SESSION_BUS_ADDRESS");
            if bounded(asked, STREAMS_DEADLINE).is_ok_and(|answer| answer.status.success()) {
                manager
                    .keep_its_units_on_it()
                    .unwrap_or_else(|why| panic!("{why}"));
                return Ok(manager);
            }
            let ended = manager
                .process
                .as_mut()
                .is_some_and(|process| matches!(process.try_wait(), Ok(Some(_))));
            if ended || begun.elapsed() > COMES_UP {
                panic!(
                    "the test's user manager did not come up: {}",
                    std::fs::read_to_string(manager.runtime.join("manager.log"))
                        .unwrap_or_default()
                );
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Gives the units this manager starts their own manager's runtime directory, so that what
    /// they ask of the user's service manager reaches this manager and not the one of whoever
    /// runs the tests.
    ///
    /// A user manager takes the variables of the host's environment files (`/etc/environment`
    /// through the environment generators) over those it was started with. Where such a file
    /// names `XDG_RUNTIME_DIR`, as the hosted runner's image does, the units inherit the runtime
    /// directory of whoever runs the tests, and a daemon in one of them that asks the user's
    /// service manager to start a worker reaches that manager instead of this one. The manager's
    /// own environment has priority over the generators' and is kept when the manager reads its
    /// unit files again, which every case that chooses the service start does.
    fn keep_its_units_on_it(&self) -> Result<(), String> {
        let mut set = self.systemctl(&["set-environment"]);
        set.arg(format!("XDG_RUNTIME_DIR={}", self.runtime.display()));
        let set = bounded(set, TEARDOWN_BOUND)?;
        if set.status.success() {
            Ok(())
        } else {
            Err(format!(
                "the test's user manager would not take its own runtime directory for its units: {}",
                String::from_utf8_lossy(&set.stderr).trim()
            ))
        }
    }

    /// `systemctl --user` pointed at this manager and at nothing else: with no session bus named,
    /// a manager that did not answer on its own socket is not replaced by the user's own.
    pub fn systemctl(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new("systemctl");
        command
            .arg("--user")
            .args(arguments)
            .env("XDG_RUNTIME_DIR", &self.runtime)
            .env_remove("DBUS_SESSION_BUS_ADDRESS");
        command
    }

    /// The manager's own process.
    pub fn pid(&self) -> u32 {
        self.process.as_ref().expect("the manager is running").id()
    }
}

#[cfg(target_os = "linux")]
impl Drop for UserManager {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt as _;

        // The scope belongs to the user manager of whoever runs the tests, so it is asked there.
        let mut stop = Command::new("systemctl");
        stop.args(["--user", "stop", &self.scope]);
        let stopped = bounded(stop, TEARDOWN_BOUND);
        if !stopped.as_ref().is_ok_and(|answer| answer.status.success()) {
            eprintln!("stopping {}: {stopped:?}", self.scope);
            let mut kill = Command::new("systemctl");
            kill.args(["--user", "kill", "--signal=SIGKILL", &self.scope]);
            let killed = bounded(kill, TEARDOWN_BOUND);
            eprintln!("killing what is in {}: {killed:?}", self.scope);
        }
        if let Some(mut process) = self.process.take() {
            let begun = Instant::now();
            while matches!(process.try_wait(), Ok(None)) && begun.elapsed() < STREAMS_DEADLINE {
                std::thread::sleep(Duration::from_millis(20));
            }
            // This test's own child, not collected yet, so the number is still its. A child that
            // does not go is reported, and not waited for.
            let failed = kill_and_collect(&mut process);
            if !failed.is_empty() {
                eprintln!("the test's user manager's own process{failed}");
                self.holder.hold(format!(
                    "the process of the test's user manager could not be established as ended\
                     {failed}"
                ));
            }
        }
        // Whether the scope is gone is asked of the manager that held it: a scope with nothing
        // left in it goes by itself, and the manager then describes it as inactive. Only an answer
        // that says so counts; a question that failed establishes nothing. The shared manager
        // answers late when it is busy, and the scope can take a moment to go, so the question is
        // asked again until [`TEARDOWN_BOUND`] has passed.
        let asking_until = Instant::now() + TEARDOWN_BOUND;
        let state = loop {
            let mut shown = Command::new("systemctl");
            shown.args([
                "--user",
                "show",
                "--property=ActiveState",
                "--value",
                &self.scope,
            ]);
            let left = asking_until.saturating_duration_since(Instant::now());
            let state = bounded(
                shown,
                STREAMS_DEADLINE.min(left.max(Duration::from_secs(1))),
            )
            .and_then(|answer| {
                if answer.status.success() {
                    Ok(String::from_utf8_lossy(&answer.stdout).trim().to_owned())
                } else {
                    Err(format!(
                        "systemctl --user show answered {:?}: {}",
                        answer.status.code(),
                        String::from_utf8_lossy(&answer.stderr).trim()
                    ))
                }
            });
            if matches!(state.as_deref(), Ok("inactive" | "failed")) || left.is_zero() {
                break state;
            }
            std::thread::sleep(Duration::from_millis(250));
        };
        if !matches!(state.as_deref(), Ok("inactive" | "failed")) {
            // Both are kept: something may still be running in them.
            self.holder.hold(format!(
                "the scope {} of the test's user manager could not be established as ended ({state:?}); \
                 its runtime directory is kept at {}",
                self.scope,
                self.runtime.display()
            ));
            return;
        }
        // The manager makes directories nobody may write in its runtime directory, which could not
        // be removed otherwise.
        let mut waiting = vec![self.runtime.clone()];
        while let Some(directory) = waiting.pop() {
            let _ = std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700));
            for entry in std::fs::read_dir(&directory)
                .into_iter()
                .flatten()
                .flatten()
            {
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    waiting.push(entry.path());
                }
            }
        }
        if let Err(error) = std::fs::remove_dir_all(&self.runtime) {
            eprintln!(
                "the test's user manager left {}: {error}",
                self.runtime.display()
            );
        }
    }
}
