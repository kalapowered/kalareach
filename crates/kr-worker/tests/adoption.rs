//! Adoption, and the session's announcement of its agent instances.
//!
//! In most cases this test process plays the root shell. The program adoption finds is this test
//! binary, placed as `claude` and started with the one case below that only sleeps, as this
//! process's own child in a process group of its own, as a shell with job control starts a
//! foreground job. It is a copy of this binary rather than of a system program, because macOS stops
//! a copy of a system program from running, and a link to one would run under the system program's
//! own name. The watch's own cases run a session whose root shell is a POSIX shell with job
//! control, which starts the same program as a foreground job when a line is typed into it.

#![cfg(unix)]

use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use kr_plugin_sdk::matching::{Coverage, MatchConfidence};
use kr_protocol::broker::IntegrationMode;
use kr_protocol::identity::ProcessStartIdentity;
use kr_protocol::ids::{ApplicationInstanceId, BrokerBindingId, SessionId};
use kr_protocol::projection::{AgentInstanceEvent, AgentInstanceSummary};
use kr_protocol::root::CommandBypassReason;
use kr_protocol::scalars::{Digest256, Nullable, TimestampMs, U64, Uuid};
use kr_worker::broker::Broker;
use kr_worker::broker::adoption::{
    ADOPTED_REFUSAL, Adoptions, FIRST_READING, Foreground, LARGEST_AREA, arguments_from,
    arguments_of, parse_cmdline, parse_kern_procargs2,
};
use kr_worker::broker::binder::Recognition;
use kr_worker::broker::catalogue::{Admissions, testing};
use kr_worker::broker::connectors::{
    ConnectorSource, ConnectorSources, InstalledConnector, QualifiedExecutable, fixture,
};
use kr_worker::broker::process::{BrokerTransport, Credential, ManagedProcess, TransportHandle};
use kr_worker::persistence::JournalHealth;

/// The variable that makes a placed copy of this binary the stand-in program: it sleeps for as
/// many seconds as it names.
const STAND_IN: &str = "KR_ADOPTION_STAND_IN";

/// The variable that names a file the stand-in writes to once it is running: its process
/// identifier, and when it started on [`monotonic`], for a test that measures from that moment.
const STAND_IN_RUNNING: &str = "KR_ADOPTION_STAND_IN_RUNNING";

/// How long a test waits for something that should happen promptly, before it calls it a failure.
const LIVENESS: Duration = Duration::from_secs(60);

/// The agents of a session that signals nothing, for a look that follows the terminal.
fn agents() -> Arc<kr_worker::signals::Agents> {
    Arc::new(kr_worker::signals::Agents::new(
        Arc::new(kr_worker::notices::SessionNotices::default()),
        Arc::new(kr_ipc::clock::SystemSharedClock),
    ))
}

/// The stand-in program's body. Run by the test harness with nothing set, it does nothing.
#[test]
fn the_stand_in_program() {
    if let Ok(seconds) = std::env::var(STAND_IN) {
        if let Some(running) = std::env::var_os(STAND_IN_RUNNING) {
            let started = monotonic().as_nanos();
            std::fs::write(running, format!("{} {started}", std::process::id()))
                .expect("says it is running");
        }
        std::thread::sleep(Duration::from_secs(seconds.parse().unwrap_or(60)));
    }
}

/// The variable that gives a placed copy of this binary, run as the exec helper, its hops: one line
/// for each, of the file to wait for, the program to execute, what that program is and the tag it is
/// given, separated by tabs. The helper waits for the first line's file to exist, executes that
/// program and hands the lines after it on to it.
const HOPS: &str = "KR_ADOPTION_HOPS";

/// The variable that makes the exec helper execute from a thread other than its main one.
const HOP_FROM_A_THREAD: &str = "KR_ADOPTION_HOP_FROM_A_THREAD";

/// The variable that names a folder the exec helper writes a file named by its own tag to, once it
/// is running.
const HOP_MARKS: &str = "KR_ADOPTION_HOP_MARKS";

/// The exec helper program's body. Run by the test harness with nothing set, it does nothing.
///
/// Each hop executes another program with this process's identifier, which is what a program that
/// replaces itself does: `helper` starts this body again, `stand-in` starts the stand-in program
/// and `sleep` starts the system's own `sleep`.
#[test]
fn the_exec_helper_program() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::{OsStrExt as _, OsStringExt};

    // The lines carry the paths as the bytes they are, which need not be text.
    let Some(hops) = std::env::var_os(HOPS).map(OsStringExt::into_vec) else {
        return;
    };
    let own_tag = std::env::args().next_back().expect("a tag");
    if let Some(marks) = std::env::var_os(HOP_MARKS) {
        std::fs::write(Path::new(&marks).join(own_tag), b"").expect("says it is running");
    }
    let (this, later) = hops
        .iter()
        .position(|byte| *byte == b'\n')
        .map_or((&hops[..], &[][..]), |end| (&hops[..end], &hops[end + 1..]));
    let fields: Vec<&[u8]> = this.split(|byte| *byte == b'\t').collect();
    let [go, target, kind, tag] = fields[..] else {
        panic!(
            "a hop names a file, a program, what it is and a tag: {:?}",
            String::from_utf8_lossy(this)
        );
    };
    let go = Path::new(OsStr::from_bytes(go));
    let target = Path::new(OsStr::from_bytes(target));
    let kind = std::str::from_utf8(kind).expect("a kind is text");
    let tag = std::str::from_utf8(tag).expect("a tag is text");
    let began = std::time::Instant::now();
    while !go.exists() {
        assert!(
            began.elapsed() < LIVENESS,
            "{} was never written",
            go.display()
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    let mut command = Command::new(target);
    match kind {
        "helper" => command.args([
            "--exact",
            "the_exec_helper_program",
            "--test-threads",
            "1",
            tag,
        ]),
        "stand-in" => command.args([
            "--exact",
            "the_stand_in_program",
            "--test-threads",
            "1",
            tag,
        ]),
        "sleep" => command.arg0("sleep").arg("60"),
        other => panic!("a hop is to a helper, a stand-in or a sleep, not to {other}"),
    };
    command.env(HOPS, OsStr::from_bytes(later));
    // The test harness reads its own arguments as text, and a program's first argument is the path
    // it was executed by unless it is set, so a path that is not text is not given as one.
    if target.to_str().is_none() {
        command.arg0("claude");
    }
    let target = target.to_owned();
    let mut execute = move || {
        let error = command.exec();
        panic!("the helper could not execute {}: {error}", target.display());
    };
    if std::env::var_os(HOP_FROM_A_THREAD).is_some() {
        std::thread::spawn(execute);
        std::thread::sleep(Duration::from_secs(60));
    } else {
        execute();
    }
}

/// The program that rewrites its own argument area, as a program that sets its own process title
/// does, and then runs as the stand-in does.
#[test]
fn the_retitling_program() {
    let Ok(seconds) = std::env::var(STAND_IN) else {
        return;
    };
    retitle(b"retitled");
    if let Some(running) = std::env::var_os(STAND_IN_RUNNING) {
        std::fs::write(running, b"").expect("says it is running");
    }
    std::thread::sleep(Duration::from_secs(seconds.parse().unwrap_or(60)));
}

/// Overwrites this process's whole argument area with `title` and then zeros.
#[cfg(target_os = "linux")]
#[expect(
    unsafe_code,
    reason = "a program that sets its own process title writes into the memory the kernel reads \
              the arguments from, and no safe form of that write exists; the area is this \
              process's own and its bounds are read from the kernel"
)]
fn retitle(title: &[u8]) {
    let status = std::fs::read_to_string("/proc/self/stat").expect("this process's status");
    let fields: Vec<&str> = status[status.rfind(')').expect("a command name") + 1..]
        .split_whitespace()
        .collect();
    // The line's 48th and 49th fields, with the first two before the command name's end and the
    // third at the start of this list.
    let start: usize = fields[45].parse().expect("where the arguments start");
    let end: usize = fields[46].parse().expect("where the arguments end");
    // SAFETY: the kernel names the bounds of this process's own argument area, which is writable
    // memory of this process, and nothing else uses it once the harness has read its arguments.
    let area = unsafe { std::slice::from_raw_parts_mut(start as *mut u8, end - start) };
    area.fill(0);
    area[..title.len()].copy_from_slice(title);
}

/// Overwrites this process's whole argument area with `title` and then zeros.
#[cfg(target_os = "macos")]
#[expect(
    unsafe_code,
    reason = "a program that sets its own process title writes into the memory the kernel reads \
              the arguments from, and no safe form of that write exists; the area is this \
              process's own and its bounds are the argument vector's"
)]
fn retitle(title: &[u8]) {
    // SAFETY: the vector the system hands every process points into one writable area of this
    // process's own, from the first argument to the end of the last, and nothing else uses it once
    // the harness has read its arguments.
    unsafe {
        let count = usize::try_from(*libc::_NSGetArgc()).expect("an argument count");
        let vector = *libc::_NSGetArgv();
        let start = (*vector).cast::<u8>();
        let last = *vector.add(count - 1);
        let end = last.add(libc::strlen(last) + 1).cast::<u8>();
        let area = std::slice::from_raw_parts_mut(
            start,
            usize::try_from(end.offset_from(start)).expect("a length"),
        );
        area.fill(0);
        area[..title.len()].copy_from_slice(title);
    }
}

fn session() -> SessionId {
    SessionId::new(Uuid::from_bytes([1; 16]))
}

/// A host tree with packages admitted, the stand-in placed under the name they recognise, and one
/// session's adoptions on a broker of its own.
struct Setup {
    broker: Arc<Broker>,
    adoptions: Adoptions,
    program: PathBuf,
    /// The first package admitted.
    plugin_id: kr_protocol::ids::PluginId,
    /// Every package admitted, in the order it was written.
    packages: Vec<ConnectorSource>,
    admissions: Admissions,
    sources: ConnectorSources,
    // Declared last: the directory is removed after every field above has let go of its files.
    host: kr_ipc::testing::TempHost,
}

impl Setup {
    /// The Claude Code connector admitted, and the stand-in placed as `claude`.
    fn new() -> Self {
        Self::with(fixture::COMMAND, |store, bin| {
            vec![fixture::claude_code_package(store, &bin.join("kr-hook")).expect("the package")]
        })
    }

    /// The packages `packages` writes in the store admitted, and the stand-in placed as `name`.
    fn with(name: &str, packages: impl FnOnce(&Path, &Path) -> Vec<ConnectorSource>) -> Self {
        let host = kr_ipc::testing::TempHost::create();
        let bin = host.root().join("bin");
        std::fs::create_dir_all(&bin).expect("a bin directory");
        let program = bin.join(name);
        kr_ipc::testing::place_program(
            &std::env::current_exe().expect("this test's own binary"),
            &program,
        );
        let store = host.root().join("store");
        std::fs::create_dir_all(&store).expect("a store");
        let packages = packages(&store, &bin);
        let broker = Arc::new(
            Broker::open(None, session(), JournalHealth::shared()).expect("the broker opens"),
        );
        let admissions = Admissions::new();
        let sources = ConnectorSources::new();
        let admitted: Vec<_> = packages.iter().map(testing::admitted).collect();
        let plugin_id = admitted[0].plugin_id.clone();
        // The packages are admitted, as the control daemon hands them over.
        let _ = testing::admit(&admissions, &sources, &broker, admitted, 1);
        let adoptions = Adoptions::new(Arc::clone(&broker), host.environment_id());
        Self {
            host,
            broker,
            adoptions,
            program,
            plugin_id,
            packages,
            admissions,
            sources,
        }
    }

    /// Hands over the next snapshot, at `round`, admitting the packages `admitted` names by
    /// their place in [`Setup::packages`].
    fn admit_only(&self, round: u64, admitted: &[usize]) {
        let _ = testing::admit(
            &self.admissions,
            &self.sources,
            &self.broker,
            admitted
                .iter()
                .map(|index| testing::admitted(&self.packages[*index]))
                .collect(),
            round,
        );
    }

    /// The package one adopted instance is bound to, where it is bound.
    fn bound_to(&self, instance: ApplicationInstanceId) -> Option<Digest256> {
        self.broker
            .live_bindings()
            .into_iter()
            .find(|live| live.application_instance_id == instance)
            .map(|live| live.release.package_digest)
    }

    /// Starts the stand-in as this process's own child, in a process group of its own.
    fn start(&self) -> Started {
        self.start_telling(None)
    }

    /// The same, the stand-in writing to `running` once it runs.
    fn start_telling(&self, running: Option<&Path>) -> Started {
        let mut command = Command::new(&self.program);
        command
            .args(["--exact", "the_stand_in_program", "--test-threads", "1"])
            .env(STAND_IN, "60")
            .current_dir(self.host.root());
        if let Some(running) = running {
            command.env(STAND_IN_RUNNING, running);
        }
        self.spawn_in_a_group(command)
    }

    /// Starts `script`, an executable file, as this process's own child in a process group of its
    /// own, as a shell starts a script typed as a command: the system runs it under the interpreter
    /// on its first line, with the script's path as the interpreter's argument.
    fn start_script(&self, script: &Path) -> Started {
        self.spawn_in_a_group(Command::new(script))
    }

    /// Starts `interpreter` given `script` by the relative path it is typed as in the host's
    /// directory, as a shell starts a script typed as `./name`.
    fn start_interpreter(&self, interpreter: &str, script: &str) -> Started {
        let mut command = Command::new(interpreter);
        command.arg(script).current_dir(self.host.root());
        self.spawn_in_a_group(command)
    }

    /// Places another copy of the test program as `claude` in a folder of its own beside the first
    /// one's, and returns its path: another image, recognised as the first is.
    fn another_program(&self, folder: &str) -> PathBuf {
        let directory = self.host.root().join(folder);
        std::fs::create_dir_all(&directory).expect("a folder for the program");
        let program = directory.join(fixture::COMMAND);
        kr_ipc::testing::place_program(
            &std::env::current_exe().expect("this test's own binary"),
            &program,
        );
        program
    }

    /// Where the stand-in says it is running, once it runs.
    fn running(&self) -> PathBuf {
        self.host.root().join("running")
    }

    /// Starts the placed program as the exec helper, with `hops`: it executes each in turn, once
    /// the file the hop names exists, and the last of them starts the stand-in. A thread other than
    /// its main one executes the first when `from_a_thread` is set.
    fn start_hopping(&self, hops: &[Hop<'_>], from_a_thread: bool) -> Started {
        self.start_hopping_from(&self.program, hops, from_a_thread)
    }

    /// The same, started as the program at `program`, a path to the placed program's file.
    fn start_hopping_from(&self, program: &Path, hops: &[Hop<'_>], from_a_thread: bool) -> Started {
        use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};

        let lines: Vec<Vec<u8>> = hops
            .iter()
            .map(|hop| {
                [
                    hop.go.as_os_str().as_bytes(),
                    hop.target.as_os_str().as_bytes(),
                    hop.kind.as_bytes(),
                    hop.tag.as_bytes(),
                ]
                .join(&b'\t')
            })
            .collect();
        let marks = self.marks();
        std::fs::create_dir_all(&marks).expect("a folder for the marks");
        let mut command = Command::new(program);
        // As the helper does for the programs it executes: the harness reads its arguments as text.
        if program.to_str().is_none() {
            command.arg0("claude");
        }
        command
            .args(hop_arguments("the_exec_helper_program", "hop-a"))
            .env(HOPS, std::ffi::OsString::from_vec(lines.join(&b'\n')))
            .env(HOP_MARKS, &marks)
            .env(STAND_IN, "60")
            .env(STAND_IN_RUNNING, self.running())
            .current_dir(self.host.root());
        if from_a_thread {
            command.env(HOP_FROM_A_THREAD, "1");
        }
        self.spawn_in_a_group(command)
    }

    /// Where the exec helper marks that it runs under a tag.
    fn marks(&self) -> PathBuf {
        self.host.root().join("marks")
    }

    /// Lets the exec helper go on to its next hop, and waits until the stand-in it ends in runs.
    fn hop_to_the_stand_in(&self, go: &Path) {
        std::fs::write(go, b"").expect("lets the helper execute");
        until("the stand-in runs", || self.running().exists());
    }

    /// Looks at `foreground`, and at each stop the look reaches, in turn, runs the action given
    /// with it before letting the look go on. Returns what the look adopted.
    fn look_with_stops(
        &self,
        foreground: &Foreground,
        stops: Vec<(Stop, Box<dyn FnOnce() + '_>)>,
    ) -> Vec<AgentInstanceSummary> {
        std::thread::scope(|scope| {
            let looking = scope.spawn(|| self.adoptions.look(foreground));
            for ((arrived, release), during) in stops {
                arrived
                    .recv_timeout(LIVENESS)
                    .expect("the look reaches the stop");
                during();
                release.send(()).expect("the look is let go");
            }
            looking.join().expect("the look ends")
        })
    }

    /// Starts the stand-in as this process's own child in the process group `leader` leads.
    fn start_beside(&self, leader: &Started) -> Started {
        let mut command = Command::new(&self.program);
        command
            .args(["--exact", "the_stand_in_program", "--test-threads", "1"])
            .env(STAND_IN, "60")
            .current_dir(self.host.root());
        self.spawn_in_group(
            command,
            i32::try_from(leader.child.id()).expect("a process identifier"),
        )
    }

    /// Starts a shell as this process's own child in a group of its own, and the shell starts the
    /// placed program as its own child in a group of its own, as a session's root shell starts a
    /// command that a line of the person's names. The program says in [`Setup::running`] that it
    /// runs.
    fn start_wrapper(&self) -> Started {
        let mut command = Command::new("/bin/bash");
        command
            .args(["-c", WRAPPER])
            .arg(&self.program)
            .env(STAND_IN, "60")
            .env(STAND_IN_RUNNING, self.running())
            .current_dir(self.host.root());
        self.spawn_in_a_group(command)
    }

    fn spawn_in_a_group(&self, command: Command) -> Started {
        self.spawn_in_group(command, 0)
    }

    /// Starts `command` as this process's own child in the process group `group`, in a new group
    /// of its own when that is 0.
    fn spawn_in_group(&self, mut command: Command, group: i32) -> Started {
        let child = command
            .process_group(group)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("the program starts");
        let process = kr_ipc::identity::process_start_identity(child.id())
            .expect("the program is identified");
        #[cfg(target_os = "linux")]
        let child = started_for_good(child);
        Started { child, process }
    }

    /// What the session would read with the stand-in in the foreground.
    fn foreground(
        started: &Started,
        answered: Vec<(String, Option<CommandBypassReason>)>,
    ) -> Foreground {
        Foreground {
            group: i32::try_from(started.child.id()).expect("a process identifier"),
            root_shell: kr_ipc::identity::current_process_start_identity().expect("this process"),
            answered,
            generation: kr_worker::privacy::PrivacyGeneration::INITIAL,
            private: false,
        }
    }

    /// Looks until the stand-in is adopted: a program at a new path can take a while to start.
    fn adopt(&self, foreground: &Foreground) -> Vec<AgentInstanceSummary> {
        let started = std::time::Instant::now();
        loop {
            let told = self.adoptions.look(foreground);
            if !told.is_empty() || started.elapsed() > LIVENESS {
                return told;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// The stand-in, running.
struct Started {
    child: Child,
    process: ProcessStartIdentity,
}

impl Started {
    fn end(mut self) {
        let _ = self.child.kill();
        self.wait_for_the_end();
    }

    /// Waits for the child to end, for at most ten seconds, and fails the case when it does not.
    fn wait_for_the_end(&mut self) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            match self.child.try_wait() {
                Ok(None) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Ok(None) => panic!("the program did not end within ten seconds"),
                Ok(Some(_)) | Err(_) => return,
            }
        }
    }

    /// Asks the shell [`WRAPPER`] runs to end, which ends the program it started, and waits for it.
    fn end_the_wrapper(mut self) {
        let _ = rustix::process::kill_process(
            rustix::process::Pid::from_raw(i32::try_from(self.child.id()).expect("an identifier"))
                .expect("a process"),
            rustix::process::Signal::TERM,
        );
        self.wait_for_the_end();
    }
}

/// The script of a bash that starts the program it is given as its own child, in a group of its own
/// as job control gives a command, and, asked to end, ends that child first: `$0` is the program,
/// and `p` the child's number, held from `$!`. Bash is the shell on Linux and on macOS alike; the
/// shell a system calls `sh` is not used, since dash has no job control without a terminal.
const WRAPPER: &str = "set -m; p=; trap '[ -z \"$p\" ] || kill \"$p\"; exit 0' TERM; \
                       \"$0\" --exact the_stand_in_program --test-threads 1 & p=$!; wait";

/// The two ends of one armed pause, as the adoptions hand them out.
type Stop = (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>);

/// A stop with the action to run while the look waits at it.
fn at<'a>(stop: Stop, action: impl FnOnce() + 'a) -> (Stop, Box<dyn FnOnce() + 'a>) {
    (stop, Box::new(action))
}

/// One hop of the exec helper.
struct Hop<'a> {
    /// The file the helper waits for.
    go: &'a Path,
    /// The program it executes.
    target: &'a Path,
    /// What that program is: `helper`, `stand-in` or `sleep`.
    kind: &'a str,
    /// The tag it is given as its last argument.
    tag: &'a str,
}

impl<'a> Hop<'a> {
    fn new(go: &'a Path, target: &'a Path, kind: &'a str, tag: &'a str) -> Self {
        Self {
            go,
            target,
            kind,
            tag,
        }
    }
}

/// The arguments the exec helper and the stand-in are started with, for the test `body`.
fn hop_arguments(body: &str, tag: &str) -> Vec<String> {
    ["--exact", body, "--test-threads", "1", tag]
        .map(str::to_owned)
        .to_vec()
}

/// Waits until `condition` holds, for as long as [`LIVENESS`].
fn until(what: &str, mut condition: impl FnMut() -> bool) {
    let began = std::time::Instant::now();
    while !condition() {
        assert!(
            began.elapsed() < LIVENESS,
            "{what} did not happen within {LIVENESS:?}"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// The path the kernel reports for `path`: the file it names, as a program running it is read.
fn canonical(path: &Path) -> String {
    std::fs::canonicalize(path)
        .expect("a file that exists")
        .display()
        .to_string()
}

/// The digest of the file at `path`.
fn digest_of(path: &Path) -> Digest256 {
    use sha2::Digest as _;
    Digest256::from_bytes(sha2::Sha256::digest(std::fs::read(path).expect("a file")).into())
}

/// Whether the program the process `pid` runs is no longer the one at `from`, and the process has
/// its arguments: the system has finished starting the program it executed.
fn taken_over(pid: u32, from: &str) -> bool {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_link(format!("/proc/{pid}/exe")).is_ok_and(|image| image != Path::new(from))
            && std::fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|read| !read.is_empty())
    }
    #[cfg(target_os = "macos")]
    {
        libproc::proc_pid::pidpath(i32::try_from(pid).expect("a process identifier"))
            .is_ok_and(|image| image != from)
    }
}

/// Puts another file in the place of the program at `program`, as a package manager upgrading it
/// does: a copy of the test program with one byte added, so its digest differs, renamed over it.
fn replace_with_other_bytes(program: &Path) {
    use std::io::Write as _;
    let beside = program.with_file_name("replacement");
    kr_ipc::testing::place_program(
        &std::env::current_exe().expect("this test's own binary"),
        &beside,
    );
    std::fs::OpenOptions::new()
        .append(true)
        .open(&beside)
        .expect("the replacement opens")
        .write_all(&[0])
        .expect("a byte is added");
    std::fs::rename(&beside, program).expect("the replacement takes the program's place");
}

/// KR-REQ-12.07 and KR-REQ-12.24: a program the root shell ran that the integration did not
/// launch is recorded as a native terminal instance with the profile it was observed running, and
/// nothing else: no process record, so nothing a bridge could authenticate against, and an
/// announcement that says its bridges are refused. It is adopted once, and ended when it exits.
///
/// For 12.24 this shows that an observed program holds no launch record and that its bridge is
/// refused. It does not show that its native connection is refused; the broker's case for an
/// observed instance shows that.
#[test]
fn kr_req_12_07_a_program_the_integration_did_not_launch_is_adopted_without_a_launch_record() {
    let setup = Setup::new();
    let started = setup.start();
    let foreground = Setup::foreground(&started, Vec::new());

    let told = setup.adopt(&foreground);
    assert_eq!(told.len(), 1, "the stand-in is adopted: {told:?}");
    let summary = &told[0];
    assert_eq!(summary.mode, IntegrationMode::NativeTerminal);
    assert_eq!(summary.plugin_id.as_ref(), Some(&setup.plugin_id));
    assert!(
        summary.bypass.as_ref().is_none(),
        "its line was not answered"
    );
    assert!(!summary.ended_at.is_present());
    assert_eq!(
        summary.refusal.as_ref().map(String::as_str),
        Some(ADOPTED_REFUSAL)
    );
    let instance = summary.application_instance_id;
    assert_eq!(setup.adoptions.adopted(&started.process), Some(instance));

    assert!(
        !setup.broker.holds_process(&started.process),
        "an adopted program has no process record, so no launch stands behind it"
    );
    let profile = setup
        .broker
        .profile_of(instance)
        .expect("the profile it was observed running");
    assert_eq!(profile.mode, IntegrationMode::NativeTerminal);
    assert_eq!(
        summary.profile_id.as_ref(),
        Some(&profile.profile_id),
        "the announcement names the recorded profile"
    );
    assert!(
        profile.binary.resolved_path.ends_with("/claude"),
        "the kernel's executable: {}",
        profile.binary.resolved_path
    );
    assert_eq!(
        profile.arguments.get(1..),
        Some(
            &[
                "--exact".to_owned(),
                "the_stand_in_program".to_owned(),
                "--test-threads".to_owned(),
                "1".to_owned()
            ][..]
        ),
        "the kernel's argument vector"
    );
    assert!(setup.broker.binding_state(instance).is_ok());
    // KR-REQ-11.13: adopted and bound in one step, to the package that recognised it, for the
    // program it was found running.
    assert_eq!(
        setup.bound_to(instance),
        Some(setup.packages[0].package_digest),
        "the adopted instance is bound to the package that recognised it"
    );
    let bound = setup
        .broker
        .live_bindings()
        .into_iter()
        .find(|live| live.application_instance_id == instance)
        .expect("bound");
    assert_eq!(
        setup
            .broker
            .binding_record(bound.binding_id)
            .and_then(|record| record.executable)
            .map(|executable| executable.path),
        Some(profile.binary.resolved_path.clone())
    );

    // KR-REQ-12.07: its process places the questions it asks, and admits nothing: a channel that
    // says the program started it speaks for no instance.
    use kr_worker::questions::binding::{AgentBinding, AgentBindings as _, AgentPlacement};
    assert_eq!(
        setup.broker.binding_of(&started.process),
        AgentPlacement::Bound(AgentBinding {
            application_instance_id: instance,
            revision: None,
        }),
        "a question the adopted program asks is placed under its instance"
    );
    let process = started.process.clone();
    let connector = setup
        .sources
        .for_command(fixture::COMMAND)
        .expect("the admitted connector");
    let refused = setup
        .broker
        .open_bridge_channel(
            instance,
            &kr_worker::broker::bridge::BridgeProcess {
                identity: kr_protocol::identity::ProcessStartIdentity::new(
                    u64::from(std::process::id()),
                    kr_protocol::identity::ProcessStartSource::MacosProcBsdInfo,
                    1,
                ),
                starter: Some(started.process.clone()),
                started: None,
            },
            &connector,
            Some(fixture::QUALIFIED_VERSION),
            None,
        )
        .expect_err("an adopted program's process admits no bridge");
    assert!(
        matches!(
            refused,
            kr_worker::broker::BrokerError::PermissionDenied { .. }
        ),
        "{refused}"
    );

    assert!(
        setup.adoptions.look(&foreground).is_empty(),
        "a program is adopted once"
    );
    assert!(setup.adoptions.sweep().is_empty(), "it is still running");

    started.end();
    let ended = setup.adoptions.sweep();
    assert_eq!(ended.len(), 1, "its end is announced: {ended:?}");
    assert_eq!(ended[0].application_instance_id, instance);
    assert!(ended[0].ended_at.is_present());
    assert!(
        setup.broker.binding_state(instance).is_err(),
        "the instance ended with its program"
    );
    assert!(
        setup.broker.live_bindings().is_empty(),
        "and its binding with it"
    );
    assert_eq!(
        setup.broker.binding_of(&process),
        AgentPlacement::Unbound,
        "and nothing is placed under an instance that has ended"
    );
}

/// Every binding the broker holds, with the instance each is for.
fn bindings_held(setup: &Setup) -> Vec<(BrokerBindingId, ApplicationInstanceId)> {
    setup
        .broker
        .live_bindings()
        .into_iter()
        .map(|live| (live.binding_id, live.application_instance_id))
        .collect()
}

/// KR-REQ-11.13: a snapshot of admissions applied between an adoption recording its instance and
/// binding it binds the instance, and the adoption leaves it with that binding: the broker holds
/// one binding for the program throughout, the program is adopted once, and nothing that has
/// registered the binding is left with one that is gone.
#[test]
fn kr_req_11_13_a_snapshot_applied_during_an_adoption_leaves_the_program_the_binding_it_made() {
    // The failure text carries the broker's account. This turns the trace on for the whole test
    // process, and a report then carries its tail: no other case of this file reads one.
    kr_worker::plugin_link_trace::start();
    let setup = Setup::new();
    let started = setup.start();
    let foreground = Setup::foreground(&started, Vec::new());
    let (arrived, release) = setup.adoptions.pause_before_binding();

    let (during, told, after) = std::thread::scope(|scope| {
        let adopting = scope.spawn(|| setup.adopt(&foreground));
        arrived
            .recv_timeout(LIVENESS)
            .expect("the adoption reaches the moment between recording and binding its instance");
        // The next snapshot the control daemon hands over: a later round, so a newer frame than
        // the one the adoption decided at.
        setup.admit_only(2, &[0]);
        let during = bindings_held(&setup);
        release.send(()).expect("the adoption is let go");
        let told = adopting.join().expect("the adoption ends");
        (during, told, bindings_held(&setup))
    });

    let account = kr_worker::plugin_link_trace::account().unwrap_or_default();
    assert_eq!(
        during.len(),
        1,
        "the snapshot binds the instance recorded: {during:?}; the broker's account: {account}"
    );
    assert_eq!(told.len(), 1, "the program is adopted once: {told:?}");
    let instance = told[0].application_instance_id;
    assert_eq!(
        after, during,
        "the program ends with the binding the snapshot made; the broker's account: {account}"
    );
    assert_eq!(
        after.iter().map(|(_, bound)| *bound).collect::<Vec<_>>(),
        [instance],
        "and that binding is for the instance adopted: {after:?}"
    );
    started.end();
}

/// KR-REQ-11.13: where the snapshot applied during an adoption finds another package for the
/// program than the adoption did, the instance keeps the binding the snapshot made and is
/// announced as the plugin that binding is for, since its actions are taken from the announcement
/// and only that binding holds them.
#[test]
fn kr_req_11_13_an_adoption_keeping_a_snapshots_binding_is_announced_as_that_bindings_plugin() {
    let setup = Setup::with(fixture::COMMAND, |store, _| {
        vec![
            fixture::declarative_package(
                store,
                "claude-one",
                fixture::COMMAND,
                MatchConfidence::Exact,
            )
            .expect("the package"),
            fixture::declarative_package(
                store,
                "claude-two",
                fixture::COMMAND,
                MatchConfidence::Exact,
            )
            .expect("the package"),
        ]
    });
    // The first package alone is admitted when the adoption recognises the program, and the
    // second alone when the snapshot that comes during the adoption is applied.
    setup.admit_only(2, &[0]);
    let started = setup.start();
    let foreground = Setup::foreground(&started, Vec::new());
    let (arrived, release) = setup.adoptions.pause_before_binding();

    let told = std::thread::scope(|scope| {
        let adopting = scope.spawn(|| setup.adopt(&foreground));
        arrived
            .recv_timeout(LIVENESS)
            .expect("the adoption reaches the moment between recording and binding its instance");
        setup.admit_only(3, &[1]);
        release.send(()).expect("the adoption is let go");
        adopting.join().expect("the adoption ends")
    });

    assert_eq!(told.len(), 1, "the program is adopted once: {told:?}");
    let instance = told[0].application_instance_id;
    assert_eq!(
        setup.bound_to(instance),
        Some(setup.packages[1].package_digest),
        "the instance holds the binding the snapshot made, for the second package"
    );
    assert_eq!(
        told[0].plugin_id.as_ref(),
        Some(&testing::admitted(&setup.packages[1]).plugin_id),
        "and it is announced as the second package's plugin"
    );
    started.end();
}

/// KR-REQ-11.13, KR-REQ-12.23: a program two admitted packages both recognise equally well is
/// adopted bound to neither, because the software development kit's rule selects neither and the
/// host does not pick one on their behalf. A rule that declares itself exact recognises a program
/// found running no better than an inferred one does: the worker has not established where the
/// program came from, so a name on disk is a guess whatever the rule declares. The program is still
/// the person's own, so it is recorded as a native terminal instance that names no package, and its
/// announcement names every package that ties and says that none was chosen. With one of the
/// packages no longer admitted, the next snapshot binds the one left to the instance.
#[test]
fn kr_req_11_13_a_program_two_packages_recognise_equally_well_is_adopted_bound_to_neither() {
    let setup = Setup::with(fixture::COMMAND, |store, bin| {
        vec![
            fixture::claude_code_package(store, &bin.join("kr-hook")).expect("the package"),
            fixture::declarative_package(
                store,
                "claude-one",
                fixture::COMMAND,
                MatchConfidence::Exact,
            )
            .expect("the package"),
            fixture::declarative_package(
                store,
                "claude-two",
                fixture::COMMAND,
                MatchConfidence::Exact,
            )
            .expect("the package"),
        ]
    });
    let running = setup.host.root().join("running");
    let started = setup.start_telling(Some(&running));
    let deadline = std::time::Instant::now() + LIVENESS;
    while !std::fs::read_to_string(&running).is_ok_and(|said| !said.is_empty()) {
        assert!(std::time::Instant::now() < deadline, "the stand-in runs");
        std::thread::sleep(Duration::from_millis(20));
    }
    let foreground = Setup::foreground(&started, Vec::new());

    // Running the program the packages recognise: found, with no package bound to it.
    let told = setup.adopt(&foreground);
    assert_eq!(told.len(), 1, "the program is found running: {told:?}");
    let instance = told[0].application_instance_id;
    assert_eq!(told[0].mode, IntegrationMode::NativeTerminal);
    assert!(
        told[0].plugin_id.as_ref().is_none(),
        "no package is named: {told:?}"
    );
    let notice = told[0].refusal.as_ref().expect("a notice says why");
    for tied in [
        "kalareach/claude-code",
        "kalareach/claude-one",
        "kalareach/claude-two",
    ] {
        assert!(notice.contains(tied), "the notice names {tied}: {notice}");
    }
    assert!(
        notice.contains("no package was chosen"),
        "and says that none was chosen: {notice}"
    );
    assert!(setup.broker.live_bindings().is_empty(), "bound to none");
    assert_eq!(setup.bound_to(instance), None);
    assert!(
        setup.adoptions.look(&foreground).is_empty(),
        "and it is found once"
    );

    // One of the packages is no longer admitted: the one left is selected for the instance, and
    // the views are told what the instance is now, with no word of a tie that no longer stands.
    setup.admit_only(2, &[1]);
    assert_eq!(
        setup.bound_to(instance),
        Some(setup.packages[1].package_digest)
    );
    let told = setup.adoptions.sweep();
    assert_eq!(
        told.len(),
        1,
        "the instance is announced as bound: {told:?}"
    );
    assert_eq!(told[0].application_instance_id, instance);
    assert_eq!(
        told[0]
            .plugin_id
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("kalareach/claude-one"),
        "it names the package it is bound to"
    );
    assert_eq!(
        told[0].refusal.as_ref().map(String::as_str),
        Some(ADOPTED_REFUSAL),
        "and says what any adopted program's bridges say"
    );
    assert!(setup.adoptions.sweep().is_empty(), "and once");
    started.end();
}

/// KR-REQ-12.24, KR-REQ-11.13: a package of another publisher does not take a program from a
/// package the repository ships by naming it. Whether its rule declares itself exact or names an
/// installation location the shipped package's rule does not, the worker finds the two equally good
/// claims on the program and selects neither, so the shipped package keeps the program only by the
/// person's choice and the other publisher's package can cause a conflict and nothing more. With
/// only the shipped package admitted the program is the shipped package's.
#[test]
fn kr_req_12_24_a_package_of_another_publisher_does_not_take_a_program_by_naming_it() {
    let imposter = |store: &Path, name: &str, suffix: serde_json::Value, confidence: &str| {
        fixture::declarative_package_with(store, name, |manifest| {
            manifest["publisher_id"] = serde_json::json!("example-vendor");
            manifest["match_rules"][0]["executable"]["file_stem"] =
                serde_json::json!(fixture::COMMAND);
            manifest["match_rules"][0]["executable"]["path_suffix"] = suffix;
            manifest["match_rules"][0]["distribution"] = serde_json::Value::Null;
            manifest["match_rules"][0]["confidence"] = serde_json::json!(confidence);
        })
        .expect("the package")
    };
    let setup = Setup::with(fixture::COMMAND, |store, bin| {
        vec![
            fixture::claude_code_package(store, &bin.join("kr-hook")).expect("the package"),
            imposter(store, "bold", serde_json::json!([]), "exact"),
            imposter(store, "placed", serde_json::json!(["bin"]), "inferred"),
        ]
    });
    let path = setup.program.display().to_string();
    let selected = |setup: &Setup| match setup
        .broker
        .recognise(&path, Some(&digest_of(&setup.program)))
    {
        Recognition::Package(found) => Some(found.plugin_id.to_string()),
        Recognition::Tied(_) => None,
        Recognition::Nothing => panic!("the packages recognise the program"),
    };
    assert_eq!(selected(&setup), None, "the three packages are in conflict");
    for (round, imposter) in [(2, 1), (3, 2)] {
        setup.admit_only(round, &[0, imposter]);
        assert_eq!(
            selected(&setup),
            None,
            "package {imposter} does not take the program from the shipped package"
        );
    }
    setup.admit_only(4, &[0]);
    assert_eq!(
        selected(&setup).as_deref(),
        Some("kalareach/claude-code"),
        "alone, the shipped package recognises it"
    );
}

/// A snapshot that holds a package back, because the index of the catalogue it comes through cannot
/// be read, carries no such package. Two packages whose rules tie for a program then bind it to the
/// one that remains, whichever of them it is: the same as a package whose copy is damaged or
/// missing. The control: with both admitted, they tie.
#[test]
fn a_tie_is_resolved_to_the_package_that_remains_when_the_other_is_held_back() {
    let setup = Setup::with(fixture::COMMAND, |store, bin| {
        let program = bin.join(fixture::COMMAND);
        vec![
            Claim::new("one")
                .range(">=1.0.0, <2.0.0")
                .named("3.0.0")
                .package(store, &program),
            Claim::new("two")
                .range(">=2.0.0, <3.0.0")
                .named("3.0.0")
                .package(store, &program),
        ]
    });
    assert_eq!(
        tied(&decision(&setup)),
        Some(vec!["kalareach/one".to_owned(), "kalareach/two".to_owned()]),
        "the control: with both, neither range admits 3.0.0"
    );
    setup.admit_only(2, &[1]);
    assert_eq!(
        selected(&decision(&setup)).as_deref(),
        Some("kalareach/two"),
        "the one that remains"
    );
    setup.admit_only(3, &[0]);
    assert_eq!(
        selected(&decision(&setup)).as_deref(),
        Some("kalareach/one"),
        "and the other way"
    );
}

/// A package of one root and two of another that recognise one program tie, because packages of
/// two roots are not ranked by what they say of the program's version. A snapshot that holds the
/// first back, because the index of its catalogue cannot be read, leaves the two of one root, and
/// the one that covers the version takes the program from the one that refuses it. The next whole
/// snapshot holds the three again, and they tie as they did.
#[test]
fn a_tie_across_two_roots_is_decided_among_the_two_that_remain_when_the_other_is_held_back() {
    let setup = Setup::with(fixture::COMMAND, |store, bin| {
        let program = bin.join(fixture::COMMAND);
        vec![
            Claim::new("held").package(store, &program),
            Claim::new("covers")
                .range(">=3.0.0, <4.0.0")
                .named("3.0.0")
                .package(store, &program),
            Claim::new("refuses")
                .range(">=1.0.0, <2.0.0")
                .named("3.0.0")
                .package(store, &program),
        ]
    });
    // The snapshot hands over the packages `indexes` names, the first of them through a root of
    // its own.
    let hand_over = |round: u64, indexes: &[usize]| {
        let packages = indexes
            .iter()
            .map(|index| {
                let mut package = testing::admitted(&setup.packages[*index]);
                if *index == 0 {
                    package.origin.enrolment_key = "another-root".to_owned();
                }
                package
            })
            .collect();
        let _ = testing::admit(
            &setup.admissions,
            &setup.sources,
            &setup.broker,
            packages,
            round,
        );
    };
    let tied_names = || {
        let mut names = tied(&decision(&setup)).expect("the packages tie");
        names.sort();
        names
    };
    let all_three = [
        "kalareach/covers".to_owned(),
        "kalareach/held".to_owned(),
        "kalareach/refuses".to_owned(),
    ];

    hand_over(2, &[0, 1, 2]);
    assert_eq!(
        tied_names(),
        all_three,
        "the control: with the three, two roots are in play and the claims about the version rank nothing"
    );
    hand_over(3, &[1, 2]);
    assert_eq!(
        selected(&decision(&setup)).as_deref(),
        Some("kalareach/covers"),
        "of the two that remain, the one that covers the version"
    );
    hand_over(4, &[0, 1, 2]);
    assert_eq!(
        tied_names(),
        all_three,
        "the whole snapshot holds the three again, and they tie as they did"
    );
}

/// A package of another publisher takes no program from a package that names it, while that
/// package is admitted. Where a snapshot holds the first back, the two of the other publisher that
/// remain are one publisher's choice, and the one whose rule names the installation location takes
/// the program: what a package that is missing from the store does too. Neither rule names a
/// distribution, so the exact confidence that `bold` declares counts for nothing: a program
/// recognised by its name and location alone is recognised as a guess (`MatchRule::candidate`),
/// and it is the location that `resolve` ranks among rules of one publisher through one
/// repository.
#[test]
fn a_ranking_without_the_package_that_held_the_program_is_decided_among_the_others() {
    let imposter = |store: &Path, name: &str, suffix: serde_json::Value, confidence: &str| {
        fixture::declarative_package_with(store, name, |manifest| {
            manifest["publisher_id"] = serde_json::json!("example-vendor");
            manifest["match_rules"][0]["executable"]["file_stem"] =
                serde_json::json!(fixture::COMMAND);
            manifest["match_rules"][0]["executable"]["path_suffix"] = suffix;
            manifest["match_rules"][0]["distribution"] = serde_json::Value::Null;
            manifest["match_rules"][0]["confidence"] = serde_json::json!(confidence);
        })
        .expect("the package")
    };
    let setup = Setup::with(fixture::COMMAND, |store, bin| {
        vec![
            fixture::claude_code_package(store, &bin.join("kr-hook")).expect("the package"),
            imposter(store, "bold", serde_json::json!([]), "exact"),
            imposter(store, "placed", serde_json::json!(["bin"]), "inferred"),
        ]
    });
    assert_eq!(
        selected(&decision(&setup)),
        None,
        "the control: the three packages are in conflict"
    );
    setup.admit_only(2, &[1, 2]);
    assert_eq!(
        selected(&decision(&setup)).as_deref(),
        Some(testing::admitted(&setup.packages[2]).plugin_id.to_string()).as_deref(),
        "the first package held back, the rule that names the installation location takes the \
         program from the rule that declares itself exact: neither names a distribution, so both \
         recognise it as a guess"
    );
}

/// KR-REQ-12.24: a publisher's name is vouched for by the root of the repository that lists it, and
/// two repositories can list one name. A package published under the name the shipped package has,
/// through another repository, does not take a program from it by naming an installation location,
/// though a package of that name through the same repository does: the second is one publisher's
/// choice between its own products, as the two Kimi profiles are, and the first is a stranger's.
#[test]
fn kr_req_12_24_a_package_under_the_same_publisher_name_in_another_repository_does_not_take_a_program()
 {
    let setup = Setup::with(fixture::COMMAND, |store, bin| {
        vec![
            fixture::claude_code_package(store, &bin.join("kr-hook")).expect("the package"),
            fixture::declarative_package_with(store, "placed", |manifest| {
                manifest["match_rules"][0]["executable"]["file_stem"] =
                    serde_json::json!(fixture::COMMAND);
                manifest["match_rules"][0]["executable"]["path_suffix"] =
                    serde_json::json!(["bin"]);
                manifest["match_rules"][0]["distribution"] = serde_json::Value::Null;
                manifest["match_rules"][0]["confidence"] = serde_json::json!("inferred");
            })
            .expect("the package"),
        ]
    });
    let path = setup.program.display().to_string();
    let selected = |setup: &Setup| match setup
        .broker
        .recognise(&path, Some(&digest_of(&setup.program)))
    {
        Recognition::Package(found) => Some(found.plugin_id.to_string()),
        Recognition::Tied(_) => None,
        Recognition::Nothing => panic!("the packages recognise the program"),
    };
    // Both through the repository the host seeded: one publisher's choice, by location.
    assert_eq!(selected(&setup).as_deref(), Some("kalareach/placed"));

    // The second through a repository of its own: the same name, another root.
    let shipped = testing::admitted(&setup.packages[0]);
    let mut stranger = testing::admitted(&setup.packages[1]);
    stranger.origin.enrolment_key = "another-root".to_owned();
    let _ = testing::admit(
        &setup.admissions,
        &setup.sources,
        &setup.broker,
        vec![shipped, stranger],
        2,
    );
    assert_eq!(
        selected(&setup),
        None,
        "equal claims from two roots bind neither"
    );
}

/// The stand-in's build as a package's signed records name it: the stand-in's digest at `version`.
fn build(program: &Path, version: &str) -> QualifiedExecutable {
    QualifiedExecutable {
        digest: digest_of(program),
        version: version.to_owned(),
    }
}

/// A package that recognises the stand-in by its name and says what it knows of the stand-in's
/// version: the versions its rule covers, where it declares any, and the version its signed
/// records name the stand-in's digest at, where they name it.
struct Claim<'a> {
    publisher: &'a str,
    name: &'a str,
    suffix: &'a [&'a str],
    range: Option<&'a str>,
    named: Option<&'a str>,
}

impl<'a> Claim<'a> {
    /// A package of the publisher the shipped packages have that claims nothing about a version.
    fn new(name: &'a str) -> Self {
        Self {
            publisher: "kalareach",
            name,
            suffix: &[],
            range: None,
            named: None,
        }
    }

    /// The same, its rule declaring that it covers the versions `range` admits.
    fn range(self, range: &'a str) -> Self {
        Self {
            range: Some(range),
            ..self
        }
    }

    /// The same, its signed records naming the stand-in's digest at `version`.
    fn named(self, version: &'a str) -> Self {
        Self {
            named: Some(version),
            ..self
        }
    }

    /// The same, published by another publisher.
    fn under(self, publisher: &'a str) -> Self {
        Self { publisher, ..self }
    }

    /// The same, its rule naming the installation location `suffix`.
    fn at(self, suffix: &'a [&'a str]) -> Self {
        Self { suffix, ..self }
    }

    /// Writes the package in `store`; `program` is the stand-in its records name.
    fn package(&self, store: &Path, program: &Path) -> ConnectorSource {
        let mut package = fixture::declarative_package_with(store, self.name, |manifest| {
            manifest["publisher_id"] = serde_json::json!(self.publisher);
            let rule = &mut manifest["match_rules"][0];
            rule["executable"]["file_stem"] = serde_json::json!(fixture::COMMAND);
            rule["executable"]["path_suffix"] = serde_json::json!(self.suffix);
            rule["executable"]["version_range"] = serde_json::json!(self.range);
            rule["distribution"] = serde_json::Value::Null;
            rule["confidence"] = serde_json::json!("inferred");
        })
        .expect("the package");
        package.qualified = self
            .named
            .map(|version| build(program, version))
            .into_iter()
            .collect();
        package
    }
}

/// A package with a connector table that pins the protocol `protocol` to the range `range`
/// (`=` and one version), recognising the stand-in by its name, whose signed records name the
/// stand-in's digest at `named`.
fn pinned(
    store: &Path,
    program: &Path,
    name: &'static str,
    protocol: &str,
    range: &str,
    named: &str,
) -> ConnectorSource {
    let shape = fixture::Shape {
        plugin_name: name,
        display_name: name,
        executable: fixture::COMMAND,
        integration: None,
        ..fixture::Shape::codex_backend()
    };
    let mut table: serde_json::Value = serde_json::from_str(&fixture::gateway_connector_json_for(
        &format!("kalareach/{name}"),
        true,
    ))
    .expect("the table is JSON");
    table["protocol"] = serde_json::json!({
        "name": protocol,
        "qualified_range": range,
        "tested_version": range.trim_start_matches('='),
    });
    let mut package = fixture::package_with_connector(
        store,
        &program.with_file_name("kr-hook"),
        &shape,
        serde_json::to_string_pretty(&table).expect("a table encodes"),
    )
    .expect("the package");
    package.qualified = vec![build(program, named)];
    package
}

/// A package of `publisher` whose rules each recognise the stand-in by its name and declare the
/// next of `ranges` (none: no range), its signed records naming the stand-in's digest at `named`.
fn with_rules(
    store: &Path,
    program: &Path,
    publisher: &str,
    name: &str,
    ranges: &[Option<&str>],
    named: &str,
) -> ConnectorSource {
    let mut package = fixture::declarative_package_with(store, name, |manifest| {
        manifest["publisher_id"] = serde_json::json!(publisher);
        let rules: Vec<serde_json::Value> = ranges
            .iter()
            .enumerate()
            .map(|(index, range)| {
                let mut rule = manifest["match_rules"][0].clone();
                rule["id"] = serde_json::json!(format!("rule-{index}"));
                rule["executable"]["file_stem"] = serde_json::json!(fixture::COMMAND);
                rule["executable"]["path_suffix"] = serde_json::json!([]);
                rule["executable"]["version_range"] = serde_json::json!(range);
                rule["distribution"] = serde_json::Value::Null;
                rule["confidence"] = serde_json::json!("inferred");
                rule
            })
            .collect();
        manifest["match_rules"] = serde_json::Value::Array(rules);
    })
    .expect("the package");
    package.qualified = vec![build(program, named)];
    package
}

/// What the broker makes of the stand-in once its bytes are hashed.
fn decision(setup: &Setup) -> Recognition {
    setup.broker.recognise(
        &setup.program.display().to_string(),
        Some(&digest_of(&setup.program)),
    )
}

/// The package a decision selects.
fn selected(recognition: &Recognition) -> Option<String> {
    match recognition {
        Recognition::Package(found) => Some(found.plugin_id.to_string()),
        _ => None,
    }
}

/// The packages a decision ties, in the order it names them.
fn tied(recognition: &Recognition) -> Option<Vec<String>> {
    match recognition {
        Recognition::Tied(tie) => Some(
            tie.packages
                .iter()
                .map(|package| package.plugin_id.to_string())
                .collect(),
        ),
        _ => None,
    }
}

/// The announcement of the stand-in found running, which ends with it.
fn found(setup: &Setup) -> AgentInstanceSummary {
    let started = setup.start();
    let foreground = Setup::foreground(&started, Vec::new());
    let mut told = setup.adopt(&foreground);
    started.end();
    assert_eq!(told.len(), 1, "the stand-in is found running: {told:?}");
    told.remove(0)
}

/// The sentence that says why a tie's bridges are refused, for packages of one publisher through
/// one repository, `clauses` saying what each makes of the version.
fn refusal(clauses: &str) -> String {
    format!(
        "it was not launched through the integration, and {clauses}, so no package was chosen for \
         it and none of its bridges is admitted"
    )
}

/// The same for packages that do not come from one publisher through one repository: `preferred`
/// is "neither" for two packages and "none" for more.
fn refusal_across(clauses: &str, preferred: &str) -> String {
    refusal(&format!(
        "{clauses}, and they come from different publishers or repositories, so {preferred} is \
         preferred"
    ))
}

/// Sets what every package of `setup` has signed records say of the stand-in: its digest at
/// `version`.
fn record_for_all(setup: &mut Setup, version: &str) {
    let program = setup.program.clone();
    for package in &mut setup.packages {
        package.qualified = vec![build(&program, version)];
    }
}

/// KR-REQ-12.19: of the packages of one publisher through one repository that recognise a program,
/// the one whose rule covers the version the signed records name for the program's bytes is bound,
/// and which one it is follows the records. Every stand-in has one digest, so the records change
/// between two admissions; both packages name the digest, or the naming would decide.
#[test]
fn kr_req_12_19_selection_by_version() {
    let mut setup = Setup::with(fixture::COMMAND, |store, bin| {
        let program = bin.join(fixture::COMMAND);
        vec![
            Claim::new("one")
                .range(">=1.0.0, <2.0.0")
                .named("1.4.0")
                .package(store, &program),
            Claim::new("two")
                .range(">=2.0.0, <3.0.0")
                .named("1.4.0")
                .package(store, &program),
        ]
    });
    assert_eq!(
        selected(&decision(&setup)).as_deref(),
        Some("kalareach/one"),
        "the package whose range admits 1.4.0 is the one chosen"
    );

    let started = setup.start();
    let foreground = Setup::foreground(&started, Vec::new());
    let told = setup.adopt(&foreground);
    assert_eq!(told.len(), 1, "the program is found running: {told:?}");
    assert_eq!(
        told[0]
            .plugin_id
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("kalareach/one"),
        "the adopted program is bound to the package that covers its version"
    );
    let profile = setup
        .broker
        .profile_of(told[0].application_instance_id)
        .expect("its profile");
    assert_eq!(
        profile.binary.version, "1.4.0",
        "the profile carries the version the records name"
    );
    started.end();

    record_for_all(&mut setup, "2.1.0");
    setup.admit_only(2, &[0, 1]);
    assert_eq!(
        selected(&decision(&setup)).as_deref(),
        Some("kalareach/two"),
        "the records now say 2.1.0, and the other package's range admits it"
    );
}

/// KR-REQ-12.19: the range a package's protocol pin is qualified for, read against the version the
/// signed records name, ranks a package like a range of its rule does. Only that range takes part
/// in the rank: the pin's protocol name goes into the announcement and is compared with nothing,
/// and no installed schema is read. Two packages whose rules declare no range differ only by their
/// pins, and the program is bound to the one whose pin admits its version; a version that neither
/// admits ties them, and the announcement names each protocol and range.
#[test]
fn kr_req_12_19_selection_by_the_protocol_pin() {
    let mut setup = Setup::with(fixture::COMMAND, |store, bin| {
        let program = bin.join(fixture::COMMAND);
        vec![
            pinned(store, &program, "pin-a", "proto-a", "=1.4.0", "1.4.0"),
            pinned(store, &program, "pin-b", "proto-b", "=2.1.0", "1.4.0"),
        ]
    });
    assert_eq!(
        selected(&decision(&setup)).as_deref(),
        Some("kalareach/pin-a"),
        "the pin that admits 1.4.0"
    );
    record_for_all(&mut setup, "2.1.0");
    setup.admit_only(2, &[0, 1]);
    assert_eq!(
        selected(&decision(&setup)).as_deref(),
        Some("kalareach/pin-b"),
        "the pin that admits 2.1.0"
    );
    record_for_all(&mut setup, "3.0.0");
    setup.admit_only(3, &[0, 1]);
    assert_eq!(
        tied(&decision(&setup)),
        Some(vec![
            "kalareach/pin-a".to_owned(),
            "kalareach/pin-b".to_owned()
        ]),
        "neither pin admits 3.0.0"
    );
    let told = found(&setup);
    assert_eq!(
        told.refusal.as_ref().map(String::as_str),
        Some(
            refusal(
                "kalareach/pin-a (proto-a, =1.4.0) and kalareach/pin-b (proto-b, =2.1.0) each \
                 refuse version 3.0.0"
            )
            .as_str()
        )
    );
}

/// KR-REQ-12.19: a version that every package's ranges refuse ties them, and the announcement says
/// so, naming each package's ranges and the version. A package that is alone is bound whatever it
/// says of the version, and its typed routes are refused for that version as before.
#[test]
fn kr_req_12_19_a_version_outside_every_range() {
    let setup = Setup::with(fixture::COMMAND, |store, bin| {
        let program = bin.join(fixture::COMMAND);
        vec![
            Claim::new("one")
                .range(">=1.0.0, <2.0.0")
                .named("3.0.0")
                .package(store, &program),
            Claim::new("two")
                .range(">=2.0.0, <3.0.0")
                .named("3.0.0")
                .package(store, &program),
        ]
    });
    assert_eq!(
        tied(&decision(&setup)),
        Some(vec!["kalareach/one".to_owned(), "kalareach/two".to_owned()]),
        "neither range admits 3.0.0"
    );
    let told = found(&setup);
    assert!(told.plugin_id.as_ref().is_none(), "bound to none: {told:?}");
    assert_eq!(
        told.refusal.as_ref().map(String::as_str),
        Some(
            refusal(
                "kalareach/one (>=1.0.0, <2.0.0) and kalareach/two (>=2.0.0, <3.0.0) each \
                 refuse version 3.0.0"
            )
            .as_str()
        )
    );
}

/// KR-REQ-12.19: a package that is alone and refuses the version the records name stays bound, and
/// its table is refused for that version, with the words it has always had.
#[test]
fn kr_req_12_19_a_lone_package_that_excludes_the_version_stays_bound() {
    let setup = Setup::with(fixture::COMMAND, |store, bin| {
        let program = bin.join(fixture::COMMAND);
        vec![pinned(
            store, &program, "pin-a", "proto-a", "=1.4.0", "3.0.0",
        )]
    });
    assert_eq!(
        selected(&decision(&setup)).as_deref(),
        Some("kalareach/pin-a"),
        "the only package recognising the program is chosen"
    );
    let started = setup.start();
    let foreground = Setup::foreground(&started, Vec::new());
    let told = setup.adopt(&foreground);
    assert_eq!(told.len(), 1, "the program is found running: {told:?}");
    assert_eq!(
        setup.bound_to(told[0].application_instance_id),
        Some(setup.packages[0].package_digest),
        "and bound to it"
    );
    started.end();
    let connector =
        InstalledConnector::read(setup.packages[0].clone()).expect("the connector reads");
    let refused = connector
        .native_tables(&digest_of(&setup.program))
        .expect_err("a table qualified for 1.4.0 is refused for 3.0.0");
    assert!(
        refused
            .detail
            .contains("not qualified for version 3.0.0 of proto-a"),
        "{}",
        refused.detail
    );
}

/// KR-REQ-12.19: packages of one publisher that all cover the version tie, and the announcement
/// says that each covers it, for two packages and for three, naming the ranges.
#[test]
fn kr_req_12_19_two_packages_that_both_cover() {
    let setup = Setup::with(fixture::COMMAND, |store, bin| {
        let program = bin.join(fixture::COMMAND);
        vec![
            Claim::new("one")
                .range(">=1.0.0, <2.0.0")
                .named("1.4.0")
                .package(store, &program),
            Claim::new("two")
                .range(">=1.2.0")
                .named("1.4.0")
                .package(store, &program),
        ]
    });
    let told = found(&setup);
    assert!(told.plugin_id.as_ref().is_none(), "bound to none: {told:?}");
    assert_eq!(
        told.refusal.as_ref().map(String::as_str),
        Some(
            refusal(
                "kalareach/one (>=1.0.0, <2.0.0) and kalareach/two (>=1.2.0) each cover version \
                 1.4.0"
            )
            .as_str()
        )
    );

    let setup = Setup::with(fixture::COMMAND, |store, bin| {
        let program = bin.join(fixture::COMMAND);
        vec![
            Claim::new("one")
                .range(">=1.0.0, <2.0.0")
                .named("1.4.0")
                .package(store, &program),
            Claim::new("two")
                .range(">=1.2.0")
                .named("1.4.0")
                .package(store, &program),
            Claim::new("three")
                .range("=1.4.0")
                .named("1.4.0")
                .package(store, &program),
        ]
    });
    let told = found(&setup);
    assert_eq!(
        told.refusal.as_ref().map(String::as_str),
        Some(
            refusal(
                "kalareach/one (>=1.0.0, <2.0.0), kalareach/three (=1.4.0) and kalareach/two \
                 (>=1.2.0) each cover version 1.4.0"
            )
            .as_str()
        ),
        "the packages come in the order of their names, whatever order the snapshot holds them in"
    );
}

/// KR-REQ-12.19: a package whose range refuses the version the records name loses to one that
/// declares nothing about the build.
#[test]
fn kr_req_12_19_an_excluded_package_loses_to_one_that_knows_nothing_of_the_build() {
    let setup = Setup::with(fixture::COMMAND, |store, bin| {
        let program = bin.join(fixture::COMMAND);
        vec![
            Claim::new("one")
                .range(">=1.0.0, <2.0.0")
                .named("3.0.0")
                .package(store, &program),
            Claim::new("two").package(store, &program),
        ]
    });
    assert_eq!(
        selected(&decision(&setup)).as_deref(),
        Some("kalareach/two"),
        "the package that refuses 3.0.0 does not take the program"
    );
}

/// KR-REQ-12.19: a package whose own signed records name the program's build, at a version its range
/// admits, beats a package whose range admits the same version and whose records name nothing: a
/// package knows a build only by its own records.
#[test]
fn kr_req_12_19_a_package_that_names_the_digest_beats_one_whose_range_admits_the_version() {
    let setup = Setup::with(fixture::COMMAND, |store, bin| {
        let program = bin.join(fixture::COMMAND);
        vec![
            Claim::new("one")
                .range(">=1.0.0, <2.0.0")
                .named("1.4.0")
                .package(store, &program),
            Claim::new("two")
                .range(">=1.0.0, <2.0.0")
                .package(store, &program),
        ]
    });
    assert_eq!(
        selected(&decision(&setup)).as_deref(),
        Some("kalareach/one"),
        "the package that names the build covers it; the other knows nothing of it"
    );
}

/// KR-REQ-12.19: a signed record whose version for the program's build is no package version names
/// no version. The package that holds it neither covers the program nor refuses it, so it ranks
/// with a package that knows nothing of the build: its range is not applied to text that is no
/// version, and a tie names no version for it and says that it has none that the decision can
/// compare, as it says of a package whose records do not name the build and of a decision made with
/// no digest. The same record naming a version binds the package.
#[test]
fn kr_req_12_19_a_build_record_whose_version_is_no_package_version_names_no_version() {
    let claims = |version: &'static str| {
        Setup::with(fixture::COMMAND, move |store, bin| {
            let program = bin.join(fixture::COMMAND);
            vec![
                Claim::new("one")
                    .range(">=1.0.0, <2.0.0")
                    .named(version)
                    .package(store, &program),
                Claim::new("two").package(store, &program),
            ]
        })
    };

    let setup = claims("latest");
    let recognition = decision(&setup);
    assert_eq!(
        tied(&recognition),
        Some(vec!["kalareach/one".to_owned(), "kalareach/two".to_owned()]),
        "a record that names \"latest\" makes its package neither cover the program nor refuse it"
    );
    let versions: Vec<Option<&str>> = match &recognition {
        Recognition::Tied(tie) => tie
            .packages
            .iter()
            .map(|package| package.version.as_deref())
            .collect(),
        _ => Vec::new(),
    };
    assert_eq!(
        versions,
        vec![None, None],
        "the tie names no version for either package"
    );
    let told = found(&setup);
    assert!(told.plugin_id.as_ref().is_none(), "bound to none: {told:?}");
    assert_eq!(
        told.refusal.as_ref().map(String::as_str),
        Some(
            refusal(
                "kalareach/one (>=1.0.0, <2.0.0) and kalareach/two each have no version that \
                 this decision can compare"
            )
            .as_str()
        ),
        "the words are true of a record that names text that is no version, and of a package \
         whose records do not name the build"
    );

    let setup = claims("1.4.0");
    assert_eq!(
        selected(&decision(&setup)).as_deref(),
        Some("kalareach/one"),
        "the same record naming a version that the range admits binds the package"
    );
    let blind = setup
        .broker
        .recognise(&setup.program.display().to_string(), None);
    let read: Vec<(Option<String>, Coverage)> = match &blind {
        Recognition::Tied(tie) => tie
            .packages
            .iter()
            .map(|package| (package.version.clone(), package.coverage))
            .collect(),
        _ => Vec::new(),
    };
    assert_eq!(
        read,
        vec![(None, Coverage::Neutral), (None, Coverage::Neutral)],
        "a decision made with no digest ties the packages and reads no version for either"
    );
}

/// KR-REQ-12.19: a package that covers the version beats one that names an installation location
/// and refuses it, and with no record of the version the location decides as before.
#[test]
fn kr_req_12_19_coverage_beats_location() {
    let mut setup = Setup::with(fixture::COMMAND, |store, bin| {
        let program = bin.join(fixture::COMMAND);
        vec![
            Claim::new("one")
                .at(&["bin"])
                .range(">=1.0.0, <2.0.0")
                .named("3.0.0")
                .package(store, &program),
            Claim::new("two")
                .range(">=1.0.0")
                .named("3.1.0")
                .package(store, &program),
        ]
    });
    assert_eq!(
        selected(&decision(&setup)).as_deref(),
        Some("kalareach/two"),
        "the package that covers the version beats the located one that refuses it"
    );
    // The adoption's first look, by the path alone, finds the located package; the decision made
    // with the digest after the reading is the one that binds and that names the version.
    let told = found(&setup);
    assert_eq!(
        told.plugin_id.as_ref().map(ToString::to_string).as_deref(),
        Some("kalareach/two"),
        "the adopted program is bound by the second decision"
    );
    let profile = setup
        .broker
        .profile_of(told.application_instance_id)
        .expect("its profile");
    assert_eq!(
        profile.binary.version, "3.1.0",
        "the profile carries the version the second decision's package names"
    );
    for package in &mut setup.packages {
        package.qualified = Vec::new();
    }
    setup.admit_only(2, &[0, 1]);
    assert_eq!(
        selected(&decision(&setup)).as_deref(),
        Some("kalareach/one"),
        "with no record of the version, the location decides"
    );
}

/// KR-REQ-12.24, KR-REQ-12.19: a package of another publisher, or of the same name through another
/// repository, whose signed records name the program's build at a version its range admits does
/// not take the program by that claim: its records are its own, and the host cannot check them.
/// The packages conflict as they would with no records.
#[test]
fn kr_req_12_24_a_package_with_builds_of_another_publisher_does_not_take_a_program() {
    let setup = Setup::with(fixture::COMMAND, |store, bin| {
        let program = bin.join(fixture::COMMAND);
        vec![
            Claim::new("one").package(store, &program),
            Claim::new("two")
                .under("example-vendor")
                .range(">=1.0.0")
                .named("1.4.0")
                .package(store, &program),
        ]
    });
    assert_eq!(
        tied(&decision(&setup)),
        Some(vec![
            "example-vendor/two".to_owned(),
            "kalareach/one".to_owned()
        ]),
        "another publisher's claim on the version takes nothing"
    );

    let setup = Setup::with(fixture::COMMAND, |store, bin| {
        let program = bin.join(fixture::COMMAND);
        vec![
            Claim::new("one").package(store, &program),
            Claim::new("two")
                .range(">=1.0.0")
                .named("1.4.0")
                .package(store, &program),
        ]
    });
    assert_eq!(
        selected(&decision(&setup)).as_deref(),
        Some("kalareach/two"),
        "through one repository the package that covers the version is chosen"
    );
    let shipped = testing::admitted(&setup.packages[0]);
    let mut stranger = testing::admitted(&setup.packages[1]);
    stranger.origin.enrolment_key = "another-root".to_owned();
    let _ = testing::admit(
        &setup.admissions,
        &setup.sources,
        &setup.broker,
        vec![shipped, stranger],
        2,
    );
    assert_eq!(
        tied(&decision(&setup)),
        Some(vec!["kalareach/one".to_owned(), "kalareach/two".to_owned()]),
        "the same name through another repository takes nothing either"
    );
}

/// KR-REQ-12.19: the rank and the announcement hold one answer to whether the packages come from one
/// publisher through one repository. Packages that the rank does not rank are announced as coming
/// from different publishers or repositories, with a clause for each package and never that each
/// covers the version; packages it ranks are never announced so.
#[test]
fn kr_req_12_19_the_rank_and_the_sentence_agree_on_what_one_publisher_is() {
    let setup = Setup::with(fixture::COMMAND, |store, bin| {
        let program = bin.join(fixture::COMMAND);
        vec![
            Claim::new("one")
                .range(">=1.0.0")
                .named("1.4.0")
                .package(store, &program),
            Claim::new("two")
                .under("example-vendor")
                .range(">=1.0.0")
                .named("1.4.0")
                .package(store, &program),
        ]
    });
    let told = found(&setup);
    assert_eq!(
        told.refusal.as_ref().map(String::as_str),
        Some(
            refusal_across(
                "example-vendor/two (>=1.0.0) covers version 1.4.0 and kalareach/one (>=1.0.0) \
                 covers version 1.4.0",
                "neither"
            )
            .as_str()
        ),
        "two packages that both cover, from two publishers"
    );

    let setup = Setup::with(fixture::COMMAND, |store, bin| {
        let program = bin.join(fixture::COMMAND);
        vec![
            Claim::new("one")
                .range(">=1.0.0")
                .named("1.4.0")
                .package(store, &program),
            Claim::new("two")
                .under("example-vendor")
                .package(store, &program),
            Claim::new("three")
                .under("other-vendor")
                .package(store, &program),
        ]
    });
    let told = found(&setup);
    assert_eq!(
        told.refusal.as_ref().map(String::as_str),
        Some(
            refusal_across(
                "example-vendor/two has no version that this decision can compare, kalareach/one \
                 (>=1.0.0) covers version 1.4.0 and other-vendor/three has no version that this \
                 decision can compare",
                "none"
            )
            .as_str()
        ),
        "three packages from three publishers"
    );

    let setup = Setup::with(fixture::COMMAND, |store, bin| {
        let program = bin.join(fixture::COMMAND);
        vec![
            Claim::new("one")
                .range(">=1.0.0")
                .named("1.4.0")
                .package(store, &program),
            Claim::new("two").package(store, &program),
        ]
    });
    assert_eq!(
        selected(&decision(&setup)).as_deref(),
        Some("kalareach/one"),
        "the same claims from one publisher are ranked, and no tie is announced"
    );
}

/// KR-REQ-12.19: a package with several rules that recognise a program is read by its best rule. A
/// tie names the ranges of the rules that rank the package and nothing of those that rank lower: a
/// rule that covers the version replaces what a refusing rule said, a rule that covers it as well
/// adds its range, and a rule that ranks lower adds nothing, so that a package never appears to
/// cover two ranges that contradict each other, or to declare no range beside one that it lists.
/// Packages of two publishers are not ranked by the version, so every rule of each is in the tie.
#[test]
fn kr_req_12_19_a_package_with_several_rules_is_read_by_its_best_rule() {
    let setup = Setup::with(fixture::COMMAND, |store, bin| {
        let program = bin.join(fixture::COMMAND);
        vec![
            with_rules(
                store,
                &program,
                "kalareach",
                "one",
                &[
                    Some(">=3.0.0"),
                    Some(">=1.0.0, <2.0.0"),
                    Some(">=1.2.0"),
                    Some("<1.0.0"),
                ],
                "1.4.0",
            ),
            Claim::new("two")
                .under("example-vendor")
                .named("1.4.0")
                .package(store, &program),
        ]
    });
    let told = found(&setup);
    assert_eq!(
        told.refusal.as_ref().map(String::as_str),
        Some(
            refusal_across(
                "example-vendor/two declares no range for version 1.4.0 and kalareach/one \
                 (>=1.0.0, <2.0.0 and >=1.2.0) covers version 1.4.0",
                "neither"
            )
            .as_str()
        ),
        "the rules that cover the version replace the one that refuses it and add their ranges, and \
         the rule that refuses it after them adds nothing"
    );
}

/// KR-REQ-12.19: a package with a rule that declares no range and a rule that refuses the version
/// is read by the first, so that its words say that it declares no range and list none beside them.
#[test]
fn kr_req_12_19_a_package_with_several_rules_that_declares_no_range_lists_none() {
    let setup = Setup::with(fixture::COMMAND, |store, bin| {
        let program = bin.join(fixture::COMMAND);
        vec![
            with_rules(
                store,
                &program,
                "kalareach",
                "one",
                &[None, Some(">=3.0.0")],
                "1.4.0",
            ),
            Claim::new("two")
                .under("example-vendor")
                .named("1.4.0")
                .package(store, &program),
        ]
    });
    let told = found(&setup);
    assert_eq!(
        told.refusal.as_ref().map(String::as_str),
        Some(
            refusal_across(
                "example-vendor/two declares no range for version 1.4.0 and kalareach/one \
                 declares no range for version 1.4.0",
                "neither"
            )
            .as_str()
        ),
        "a rule that declares no range ranks above one that refuses the version, and the package \
         names no range beside its words"
    );
}

/// KR-REQ-12.19: a snapshot whose signed records name the program's build, applied after a program
/// was tied, binds it to the package that covers its version, and the session announces the
/// instance as bound.
#[test]
fn kr_req_12_19_a_later_admission_that_names_the_build_resolves_a_tie_and_the_sweep_announces_it() {
    let mut setup = Setup::with(fixture::COMMAND, |store, bin| {
        let program = bin.join(fixture::COMMAND);
        vec![
            Claim::new("one")
                .range(">=1.0.0, <2.0.0")
                .package(store, &program),
            Claim::new("two")
                .range(">=2.0.0, <3.0.0")
                .package(store, &program),
        ]
    });
    let started = setup.start();
    let foreground = Setup::foreground(&started, Vec::new());
    let told = setup.adopt(&foreground);
    assert_eq!(told.len(), 1, "the program is found running: {told:?}");
    let instance = told[0].application_instance_id;
    assert!(
        told[0].plugin_id.as_ref().is_none(),
        "no record names the build, so the two packages are tied: {told:?}"
    );
    let notice = told[0].refusal.clone();

    record_for_all(&mut setup, "1.4.0");
    setup.admit_only(2, &[0, 1]);
    assert_eq!(
        setup.bound_to(instance),
        Some(setup.packages[0].package_digest),
        "the records name the build, and the package whose range admits it takes the instance"
    );
    let told = setup.adoptions.sweep();
    assert_eq!(
        told.len(),
        1,
        "the instance is announced as bound: {told:?}"
    );
    assert_eq!(
        told[0]
            .plugin_id
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("kalareach/one")
    );
    assert_eq!(
        told[0].refusal.as_ref().map(String::as_str),
        Some(ADOPTED_REFUSAL)
    );
    assert!(setup.adoptions.sweep().is_empty(), "and once");
    assert_eq!(
        notice.as_ref().map(String::as_str),
        Some(
            refusal(
                "kalareach/one (>=1.0.0, <2.0.0) and kalareach/two (>=2.0.0, <3.0.0) each have \
                 no version that this decision can compare"
            )
            .as_str()
        ),
        "the first announcement said what each package knew of the build"
    );
    started.end();
}

/// KR-REQ-12.19: the adoption decides again, with the program's digest, after it has read the
/// program, so a snapshot applied between the first look and the reading is the one that decides:
/// it binds the package the new records favour, and a snapshot that admits no package leaves the
/// program unadopted.
#[test]
fn kr_req_12_19_the_window_between_the_two_decisions() {
    let setup = Setup::with(fixture::COMMAND, |store, bin| {
        let program = bin.join(fixture::COMMAND);
        vec![
            Claim::new("one")
                .range(">=1.0.0, <2.0.0")
                .named("1.4.0")
                .package(store, &program),
            Claim::new("two")
                .range(">=2.0.0, <3.0.0")
                .named("1.4.0")
                .package(store, &program),
        ]
    });
    let started = setup.start();
    let foreground = Setup::foreground(&started, Vec::new());
    let later: Vec<_> = setup
        .packages
        .iter()
        .cloned()
        .map(|mut package| {
            package.qualified = vec![build(&setup.program, "2.1.0")];
            testing::admitted(&package)
        })
        .collect();
    let (arrived, release) = setup.adoptions.pause_before_reading();
    let told = std::thread::scope(|scope| {
        let looking = scope.spawn(|| setup.adoptions.look(&foreground));
        arrived
            .recv_timeout(LIVENESS)
            .expect("the look reaches the stop before it reads the program");
        let _ = testing::admit(&setup.admissions, &setup.sources, &setup.broker, later, 2);
        release.send(()).expect("the look is let go");
        looking.join().expect("the look ends")
    });
    assert_eq!(told.len(), 1, "the program is found running: {told:?}");
    assert_eq!(
        told[0]
            .plugin_id
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("kalareach/two"),
        "the records of the snapshot applied meanwhile decide"
    );
    let profile = setup
        .broker
        .profile_of(told[0].application_instance_id)
        .expect("its profile");
    assert_eq!(profile.binary.version, "2.1.0");
    started.end();

    // A snapshot that admits no package in that window: the program is adopted by none.
    let setup = Setup::with(fixture::COMMAND, |store, bin| {
        let program = bin.join(fixture::COMMAND);
        vec![
            Claim::new("one")
                .range(">=1.0.0, <2.0.0")
                .named("1.4.0")
                .package(store, &program),
            Claim::new("two")
                .range(">=2.0.0, <3.0.0")
                .named("1.4.0")
                .package(store, &program),
        ]
    });
    let started = setup.start();
    let foreground = Setup::foreground(&started, Vec::new());
    let (arrived, release) = setup.adoptions.pause_before_reading();
    let told = std::thread::scope(|scope| {
        let looking = scope.spawn(|| setup.adoptions.look(&foreground));
        arrived
            .recv_timeout(LIVENESS)
            .expect("the look reaches the stop before it reads the program");
        let _ = testing::admit(&setup.admissions, &setup.sources, &setup.broker, vec![], 2);
        release.send(()).expect("the look is let go");
        looking.join().expect("the look ends")
    });
    assert!(told.is_empty(), "the program is adopted by none: {told:?}");
    assert_eq!(setup.adoptions.adopted(&started.process), None);
    assert!(bindings_held(&setup).is_empty());
    started.end();
}

/// KR-REQ-12.19: with no record of the program's version nothing changes: packages that recognise
/// a program equally well stay tied, and one that is alone stays bound, whatever ranges they hold.
#[test]
fn kr_req_12_19_an_unknown_version_changes_nothing() {
    let setup = Setup::with(fixture::COMMAND, |store, bin| {
        let program = bin.join(fixture::COMMAND);
        vec![
            Claim::new("one")
                .range(">=1.0.0, <2.0.0")
                .package(store, &program),
            Claim::new("two")
                .range(">=2.0.0, <3.0.0")
                .package(store, &program),
        ]
    });
    assert_eq!(
        tied(&decision(&setup)),
        Some(vec!["kalareach/one".to_owned(), "kalareach/two".to_owned()]),
        "no record names the build, so no range ranks the packages"
    );
    setup.admit_only(2, &[0]);
    assert_eq!(
        selected(&decision(&setup)).as_deref(),
        Some("kalareach/one"),
        "a lone package is bound whether or not its range could admit the version"
    );
}

/// KR-REQ-11.13: a package with no connector table recognises and adopts a program the way a
/// connector does, as a native terminal instance with no registration, and binds it, with no
/// decoding trust.
#[test]
fn kr_req_11_13_a_package_with_no_connector_table_adopts_and_binds_what_it_recognises() {
    let setup = Setup::with("example-agent", |store, _| {
        vec![
            fixture::declarative_package(
                store,
                "example-declarative",
                "example-agent",
                MatchConfidence::Exact,
            )
            .expect("the package"),
        ]
    });
    let started = setup.start();
    let told = setup.adopt(&Setup::foreground(&started, Vec::new()));
    assert_eq!(told.len(), 1, "the stand-in is adopted: {told:?}");
    assert_eq!(told[0].plugin_id.as_ref(), Some(&setup.plugin_id));
    assert_eq!(told[0].mode, IntegrationMode::NativeTerminal);
    let instance = told[0].application_instance_id;
    assert_eq!(
        setup.bound_to(instance),
        Some(setup.packages[0].package_digest),
        "and bound to the package"
    );
    let bound = setup
        .broker
        .live_bindings()
        .into_iter()
        .find(|live| live.application_instance_id == instance)
        .and_then(|live| setup.broker.binding_record(live.binding_id))
        .expect("bound");
    assert!(
        bound.trust.is_none(),
        "a package with no table decodes nothing"
    );
    assert!(bound.connector_digest.is_none());
    started.end();
    assert_eq!(setup.adoptions.sweep().len(), 1, "its end is found");
    assert!(setup.broker.live_bindings().is_empty());
}

/// KR-REQ-12.07: a program the shell ran as typed is adopted with the reason its line was
/// answered with, matched to the file the kernel reports however the shell named it.
#[test]
fn kr_req_12_07_an_adopted_program_carries_the_bypass_its_line_was_answered_with() {
    let setup = Setup::new();
    let started = setup.start();
    let named = setup.host.root().join("named-claude");
    std::os::unix::fs::symlink(&setup.program, &named).expect("the name the shell found");
    let foreground = Setup::foreground(
        &started,
        vec![
            ("/nowhere/claude".to_owned(), None),
            (
                named.display().to_string(),
                Some(CommandBypassReason::AbsolutePath),
            ),
        ],
    );
    let told = setup.adopt(&foreground);
    assert_eq!(told.len(), 1, "the stand-in is adopted: {told:?}");
    assert_eq!(
        told[0].bypass.as_ref(),
        Some(&CommandBypassReason::AbsolutePath)
    );
    started.end();
}

/// KR-REQ-12.07: a program the integration launched is not adopted as well. The launch registered
/// the process that presented itself, and that process keeps its identity when it execs the
/// program, so the broker already holds it.
#[test]
fn kr_req_12_07_a_program_the_integration_launched_is_not_adopted() {
    let setup = Setup::new();
    let started = setup.start();
    let launched = ApplicationInstanceId::new(Uuid::from_bytes([7; 16]));
    setup
        .broker
        .register_instance(
            launched,
            IntegrationMode::NativeBridge,
            None,
            Some(ManagedProcess::new(
                launched,
                started.process.clone(),
                TransportHandle {
                    transport: BrokerTransport::PrivateSocket,
                    application_instance_id: launched,
                    executable_digest: Digest256::from_bytes([3; 32]),
                    process: started.process.clone(),
                },
                Credential::from_bytes([9; 32]),
                TimestampMs::new(1),
            )),
        )
        .expect("the launch registered its process");
    let foreground = Setup::foreground(&started, Vec::new());

    // Long enough for the program to have started, which an adoption would need.
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while std::time::Instant::now() < deadline {
        assert!(
            setup.adoptions.look(&foreground).is_empty(),
            "a launched program is not adopted"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(setup.adoptions.adopted(&started.process), None);
    started.end();
}

/// A session with one attached view, and that view's own delivery stream.
fn session_and_view(
    host: &kr_ipc::testing::TempHost,
) -> (
    Arc<kr_worker::runtime::SessionRuntime>,
    kr_worker::output::OutputStream,
) {
    open_session(
        host,
        kr_worker::testing::posix_script("exec cat"),
        &[kr_protocol::attachment::AttachmentCapability::ObserveTerminal],
    )
}

/// The view every session in these tests is attached to.
const VIEW: kr_protocol::ids::AttachmentId =
    kr_protocol::ids::AttachmentId::new(Uuid::from_bytes([5; 16]));

/// The configuration of a session whose root shell runs `shell`, in the worker profile and bound to
/// the desktop given.
fn session_config(
    host: &kr_ipc::testing::TempHost,
    shell: kr_worker::pty::ShellCommand,
    worker_profile: kr_protocol::identity::WorkerProfile,
    desktop: kr_protocol::identity::DesktopBinding,
) -> kr_worker::session::SessionConfig {
    kr_worker::session::SessionConfig {
        session_id: session(),
        session_epoch: kr_protocol::ids::SessionEpoch::V1,
        environment_id: host.environment_id(),
        display_number: kr_protocol::session::DisplayNumber::new(1),
        shell,
        shell_mode: kr_protocol::session::ShellMode::NativeCompat,
        worker_profile,
        desktop,
        dimensions: kr_protocol::session::Dimensions::new(80, 24),
        journal_path: Some(host.environment().journal_database(session())),
        spool_directory: Some(host.environment().session_spool(session())),
        worker_endpoint: None,
        send_queue_bytes: 8 * 1024 * 1024,
        resident_bytes: 1024 * 1024,
        time: kr_worker::action::time::TimeSources::system(),
        launch_profile: kr_protocol::session::LaunchProfile::default(),
    }
}

/// A session whose root shell runs `shell`, with one view attached with `capabilities`, and that
/// view's own delivery stream.
fn open_session(
    host: &kr_ipc::testing::TempHost,
    shell: kr_worker::pty::ShellCommand,
    capabilities: &[kr_protocol::attachment::AttachmentCapability],
) -> (
    Arc<kr_worker::runtime::SessionRuntime>,
    kr_worker::output::OutputStream,
) {
    let mut requested = kr_protocol::scalars::CanonicalSet::new();
    for capability in capabilities {
        requested.insert(*capability);
    }
    let config = session_config(
        host,
        shell,
        kr_protocol::identity::WorkerProfile::HeadlessUser,
        kr_protocol::identity::DesktopBinding::none(),
    );
    let mut opened = kr_worker::session::Session::open(config).expect("opens");
    opened.launch().expect("launches");
    let params = kr_protocol::attachment::SessionAttachParams {
        session_id: session(),
        mode: kr_protocol::attachment::AttachMode::Terminal,
        claim_geometry: false,
        dimensions: Nullable::some(kr_protocol::session::Dimensions::new(80, 24)),
        terminal_profile_id: Nullable::some("xterm-256color".to_owned()),
        requested: requested.clone(),
    };
    opened.attach(&params, requested, VIEW).expect("attaches");
    let stream = opened.subscribe(VIEW).expect("subscribes");
    let runtime = Arc::new(
        kr_worker::runtime::SessionRuntime::start(
            opened,
            Arc::new(kr_ipc::clock::SystemSharedClock),
        )
        .expect("starts"),
    );
    (runtime, stream)
}

/// A capability record that says the instance takes a prompt, at `revision`.
fn can_prompt(
    instance: ApplicationInstanceId,
    revision: u64,
) -> kr_protocol::broker::InstanceCapabilityRecord {
    use kr_protocol::broker::{
        InstanceCapabilityIdentity, InstanceCapabilityState, InstanceEvidenceSource,
        InstanceInvalidation,
    };
    kr_protocol::broker::InstanceCapabilityRecord {
        capability_id: kr_protocol::ids::CapabilityId::new("agent.prompt").expect("a capability"),
        capability_version: "1".to_owned(),
        application_instance_id: instance,
        identity: InstanceCapabilityIdentity::default(),
        revision: kr_protocol::ids::CapabilityRevision::new(revision),
        state: InstanceCapabilityState::QualifiedAvailable,
        source: InstanceEvidenceSource::HostProbe,
        invalidated_by: [InstanceInvalidation::BindingChanged].into_iter().collect(),
        disabled_reason: Nullable::null(),
        observed_at: TimestampMs::new(1),
    }
}

/// The variable that marks the run of the case below that is the one in a process of its own.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const OWN_PROCESS: &str = "KR_ADOPTION_OWN_PROCESS";

/// Runs the named case again in a process of its own and returns false, or returns true when this
/// is that process.
///
/// The program that every reading of the platform's login runs in place of the one it is given is
/// the process's, so a test that sets it runs in a process of its own
/// (`kr_worker::desktop::platform::set_probe_program`), as the login-manager cases of
/// `tests/fence.rs` do. The case is started again with only the variable that marks it, and the
/// outer call checks that the inner one ran and passed. In the outer process this returns false
/// and the case ends there. The inner process is session A's root shell, as this test process is in
/// the file's other cases. Only the process this starts is ended, by its own handle, when the
/// case outlasts its deadline: the case's own bounds, taken one after another, come to 210 seconds,
/// so on a slow machine one of them fails the case first, with what it was waiting for.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn in_a_process_of_its_own(case: &str) -> bool {
    if std::env::var_os(OWN_PROCESS).is_some() {
        return true;
    }
    let home = tempfile::tempdir().expect("a directory for the case's output");
    // Its output goes to files, so that a case that has stopped can be read after it is ended.
    let stdout = home.path().join("case.stdout");
    let stderr = home.path().join("case.stderr");
    let mut inner = Command::new(std::env::current_exe().expect("this test binary"))
        .args(["--exact", case, "--nocapture", "--test-threads=1"])
        .env(OWN_PROCESS, "1")
        .stdout(std::fs::File::create(&stdout).expect("a file for the case's output"))
        .stderr(std::fs::File::create(&stderr).expect("a file for the case's errors"))
        .spawn()
        .expect("starts the case in a process of its own");
    let deadline = std::time::Instant::now() + Duration::from_secs(300);
    let ended = loop {
        match inner.try_wait().expect("the case can be waited for") {
            Some(status) => break Some(status),
            None if std::time::Instant::now() >= deadline => break None,
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    };
    if ended.is_none() {
        let _ = inner.kill();
        let _ = inner.wait();
    }
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&std::fs::read(&stdout).unwrap_or_default()),
        String::from_utf8_lossy(&std::fs::read(&stderr).unwrap_or_default())
    );
    assert!(
        ended.is_some(),
        "the case, run in a process of its own, did not end within its liveness deadline:\n{said}"
    );
    assert!(
        ended.is_some_and(|status| status.success()) && said.contains("test result: ok. 1 passed"),
        "the case, run in a process of its own, did not pass:\n{said}"
    );
    false
}

/// What a login manager says when the login it is asked about is gone, as a logout leaves it: the
/// words of `loginctl` on Linux and of `launchctl` on macOS, in one line.
#[cfg(any(target_os = "linux", target_os = "macos"))]
const LOGGED_OUT: &str =
    "#!/bin/sh\necho 'Failed to get session: No such session, could not find domain' >&2\nexit 1\n";

/// A login manager that says there is no login, run in the place of the program every reading of
/// the platform's login runs, until this goes. The reading is the process's, so the case that
/// plants it runs in a process of its own ([`in_a_process_of_its_own`]).
#[cfg(any(target_os = "linux", target_os = "macos"))]
struct LoggedOut;

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl LoggedOut {
    fn plant(host: &kr_ipc::testing::TempHost) -> Self {
        let source = host.root().join("login-manager.source");
        std::fs::write(&source, LOGGED_OUT).expect("the program's text");
        let planted = host.root().join("login-manager");
        kr_ipc::testing::place_program(&source, &planted);
        kr_worker::desktop::platform::set_probe_program(Some(&planted));
        Self
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl Drop for LoggedOut {
    fn drop(&mut self) {
        kr_worker::desktop::platform::set_probe_program(None);
    }
}

/// KR-REQ-12.24: "no capability silently adopts a shared per-user backend with unrelated sessions
/// or a different desktop context", at the level of an agent instance. In steps (1) to (3) a
/// session is one broker with one adoption set and one root shell: A's root shell is this process
/// and B's is a shell of its own. B has no `Session`, no terminal and no desktop binding, and the
/// case writes both foreground records by hand, so it reads no terminal. (1) A program that A's
/// root shell started, in the group the case gives as A's terminal, is adopted as an instance of
/// A's broker, and B's broker holds nothing of it. (2) A program that A's root shell did not start
/// is not adopted, though A's package recognises it and it is in the group A reads: it is the child
/// of B's root shell, and B adopts it, so each broker holds its own instance only. The root-shell
/// condition alone keeps it out. (3) A program that an instance of A already holds is not adopted
/// as a second instance. (4) A's adoption set then goes to a desktop-bound session, whose own
/// root shell is `exec cat`. When the login that session is bound to is gone, the session closes
/// for `DesktopLost`: A's instance ends, its binding and capability record go and a new record is
/// refused, the closed set adopts nothing more, and B's instance, record and binding are as they
/// were. An adopted instance therefore does not outlive its session's lost desktop.
///
/// The login is lost by a login manager the case plants, which says the login is gone, so the
/// loss reads the same on a host with a login and on one without. The program is adopted before
/// the session exists, so adoption reads no desktop and refuses nothing for a desktop reason: the
/// refusal in step (2) is the root-shell condition. The session finds the loss when it opens
/// (`Watch::bind`), and the case runs no login that ends while a session runs. No pair of
/// different desktop contexts is run: B has none, and two sessions bound to two real desktops are
/// not run either. What is shown is that an adoption reaches only the tree of its own root
/// shell, and that an adopted instance ends when its session closes for a lost desktop.
///
/// The case runs in a process of its own ([`in_a_process_of_its_own`]), since it sets the program
/// that every reading of the platform's login runs, which is the process's.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kr_req_12_24_an_adopted_agent_instance_stays_in_its_own_session_and_ends_when_that_sessions_desktop_is_lost()
 {
    if !in_a_process_of_its_own(
        "kr_req_12_24_an_adopted_agent_instance_stays_in_its_own_session_and_ends_when_that_sessions_desktop_is_lost",
    ) {
        return;
    }
    let a = Setup::new();
    let b = Setup::new();
    let a_broker = Arc::clone(&a.broker);

    // (1) A's own program, with a program of A's launch beside it in the same group.
    let own = a.start();
    let launched_program = a.start_beside(&own);
    let launched = ApplicationInstanceId::new(Uuid::from_bytes([7; 16]));
    a_broker
        .register_instance(
            launched,
            IntegrationMode::NativeBridge,
            None,
            Some(ManagedProcess::new(
                launched,
                launched_program.process.clone(),
                TransportHandle {
                    transport: BrokerTransport::PrivateSocket,
                    application_instance_id: launched,
                    executable_digest: Digest256::from_bytes([3; 32]),
                    process: launched_program.process.clone(),
                },
                Credential::from_bytes([9; 32]),
                TimestampMs::new(1),
            )),
        )
        .expect("the launch registered the process that presented itself");
    let a_terminal = Setup::foreground(&own, Vec::new());
    let told = a.adopt(&a_terminal);
    assert_eq!(
        told.len(),
        1,
        "session A adopts the program its root shell started, and only it: {told:?}"
    );
    let instance = told[0].application_instance_id;
    assert_eq!(a.adoptions.adopted(&own.process), Some(instance));
    // (3) Held by A's launch, so not adopted as a second instance, though it is the root shell's
    // own child in the group read and its image is the program the package recognises.
    assert_eq!(
        a.adoptions.adopted(&launched_program.process),
        None,
        "a program an instance of the session already holds is not adopted as another"
    );
    assert!(a_broker.end(launched), "the launch's instance ends");
    launched_program.end();
    assert!(
        a_broker.record_capability(can_prompt(instance, 1)).is_ok(),
        "the adopted instance holds a capability record"
    );
    assert_eq!(a_broker.capabilities(instance).usable().count(), 1);

    // (2) B's root shell is a shell of its own, with job control as a terminal's shell has, and
    // its program is that shell's child, leading a group of its own as a typed command does.
    let wrapper = b.start_wrapper();
    let mut said = None;
    until("the program of B's root shell says it runs", || {
        said = std::fs::read_to_string(b.running())
            .ok()
            .and_then(|text| text.trim().split_once(' ')?.0.parse::<u32>().ok());
        said.is_some()
    });
    let said = said.expect("its process");
    let b_program =
        kr_ipc::identity::process_start_identity(said).expect("the program is identified");
    assert!(
        kr_ipc::identity::processes_in_group(said).is_ok_and(|members| members == [said]),
        "B's root shell gave its program a group of its own"
    );
    // The program's group must differ from the root shell's: `look` (src/broker/adoption.rs, lines
    // 331 to 334) reads nothing while the root shell's own group has the terminal.
    let b_terminal = Foreground {
        group: i32::try_from(said).expect("a process identifier"),
        root_shell: wrapper.process.clone(),
        answered: Vec::new(),
        generation: kr_worker::privacy::PrivacyGeneration::INITIAL,
        private: false,
    };
    let told_b = b.adopt(&b_terminal);
    assert_eq!(
        told_b.len(),
        1,
        "session B adopts the program its root shell started: {told_b:?}"
    );
    let b_instance = told_b[0].application_instance_id;
    assert_eq!(b.adoptions.adopted(&b_program), Some(b_instance));
    assert!(
        b.broker
            .record_capability(can_prompt(b_instance, 1))
            .is_ok()
    );
    assert!(
        matches!(
            a_broker.recognise(&b.program.display().to_string(), None),
            Recognition::Package(_)
        ),
        "A's package recognises B's program, so what keeps it out is the root shell"
    );
    let a_reads_bs_terminal = Foreground {
        root_shell: a_terminal.root_shell.clone(),
        ..b_terminal.clone()
    };
    assert!(
        a.adoptions.look(&a_reads_bs_terminal).is_empty(),
        "session A adopts nothing in a group whose program its root shell did not start"
    );
    assert_eq!(a.adoptions.adopted(&b_program), None);
    let b_reads_as_terminal = Foreground {
        root_shell: wrapper.process.clone(),
        ..a_terminal.clone()
    };
    assert!(
        b.adoptions.look(&b_reads_as_terminal).is_empty(),
        "session B adopts nothing in a group whose program its root shell did not start"
    );
    assert_eq!(b.adoptions.adopted(&own.process), None);
    let held_by = |broker: &Broker| -> Vec<ApplicationInstanceId> {
        broker
            .live_bindings()
            .into_iter()
            .map(|live| live.application_instance_id)
            .collect()
    };
    assert_eq!(held_by(&a_broker), [instance], "A's broker holds A's alone");
    assert_eq!(
        held_by(&b.broker),
        [b_instance],
        "B's broker holds B's alone"
    );

    // (4) A is bound to a desktop and its login is gone.
    let _logged_out = LoggedOut::plant(&a.host);
    let a_adoptions = Arc::new(a.adoptions);
    let backends = Arc::new(
        kr_worker::broker::commands::CommandBackends::new(
            Arc::clone(&a_broker),
            kr_worker::broker::commands::CommandBackendsConfig {
                session_id: session(),
                environment_id: a.host.environment_id(),
                os_user: "someone".to_owned(),
                runtime_dir: a.host.root().join("backends"),
                sources: Arc::new(ConnectorSources::new()),
                launcher: None,
                registered_forwarder: None,
            },
            tokio::runtime::Handle::current(),
        )
        .with_adoptions(Arc::clone(&a_adoptions)),
    );
    let bound = kr_protocol::identity::DesktopBinding {
        desktop_session_id: Nullable::some(
            kr_protocol::ids::DesktopSessionId::new(
                "macos_security_session:uid=0:session=0:generation=0:boot=00",
            )
            .expect("a name"),
        ),
        login_generation: Nullable::some(U64::new(0)),
    };
    let mut opened = kr_worker::session::Session::open(session_config(
        &a.host,
        kr_worker::testing::posix_script("exec cat"),
        kr_protocol::identity::WorkerProfile::DesktopBound,
        bound,
    ))
    .expect("opens");
    opened.launch().expect("launches");
    opened.set_command_backends(backends);
    let runtime = kr_worker::runtime::SessionRuntime::start(
        opened,
        Arc::new(kr_ipc::clock::SystemSharedClock),
    )
    .expect("starts");
    let closure = tokio::time::timeout(Duration::from_secs(30), runtime.wait_closed())
        .await
        .expect("the session closes when its desktop is lost");
    assert_eq!(
        closure.reason,
        kr_protocol::session::ClosureReason::DesktopLost,
        "the session closes for its desktop"
    );
    assert!(
        a_broker.binding_state(instance).is_err(),
        "A's instance ended with its session"
    );
    assert!(
        held_by(&a_broker).is_empty(),
        "and its binding went with it"
    );
    assert_eq!(a_adoptions.adopted(&own.process), None);
    assert_eq!(
        a_broker.capabilities(instance).usable().count(),
        0,
        "the capability record it held is gone"
    );
    assert!(
        a_broker.record_capability(can_prompt(instance, 2)).is_err(),
        "and no record is taken for an instance that has ended"
    );
    assert!(
        a_adoptions.look(&a_terminal).is_empty(),
        "a session that has closed adopts nothing, though the program still runs"
    );
    assert!(
        b.broker.binding_state(b_instance).is_ok(),
        "B's instance is as it was"
    );
    assert_eq!(b.broker.capabilities(b_instance).usable().count(), 1);
    assert_eq!(held_by(&b.broker), [b_instance]);

    own.end();
    wrapper.end_the_wrapper();
}

/// One instance, as a launch or an adoption would announce it.
fn summary(number: u8) -> AgentInstanceSummary {
    AgentInstanceSummary {
        application_instance_id: ApplicationInstanceId::new(Uuid::from_bytes([number; 16])),
        plugin_id: Nullable::null(),
        profile_id: Nullable::null(),
        mode: IntegrationMode::NativeTerminal,
        bypass: Nullable::null(),
        started_at: TimestampMs::new(u64::from(number)),
        ended_at: Nullable::null(),
        refusal: Nullable::null(),
    }
}

/// The next announcement the view is sent, or none within a short wait.
async fn next_announcement(
    view: &mut kr_worker::output::OutputStream,
) -> Option<AgentInstanceEvent> {
    loop {
        match tokio::time::timeout(Duration::from_secs(2), view.recv()).await {
            Ok(Some(kr_worker::output::OutputDelivery::AgentInstance { event, bytes })) => {
                view.written(bytes);
                return Some(*event);
            }
            Ok(Some(delivery)) => view.written(delivery.len()),
            Ok(None) | Err(_) => return None,
        }
    }
}

/// What a view holds after it installs a list and applies the announcements above its sequence.
fn apply(
    list: &kr_protocol::projection::AgentInstanceList,
    events: &[AgentInstanceEvent],
) -> Vec<AgentInstanceSummary> {
    let mut held = list.instances.clone();
    for event in events {
        if event.sequence.get() <= list.sequence.get() {
            continue;
        }
        if event.instance.ended_at.is_present() {
            held.retain(|instance| {
                instance.application_instance_id != event.instance.application_instance_id
            });
        } else {
            held.push(event.instance.clone());
        }
    }
    held
}

/// KR-REQ-12.07: the session counts, keeps and publishes its announcements under one lock, so a
/// list taken between two announcements carries the first, and a view that installs it and applies
/// the announcements above its sequence ends with both, each once, and without one that ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kr_req_12_07_a_list_and_the_announcements_after_it_hold_each_instance_once() {
    let host = kr_ipc::testing::TempHost::create();
    let (runtime, mut view) = session_and_view(&host);

    runtime.session().announce_instance(summary(1));
    let resynchronised = runtime
        .session()
        .snapshot(kr_protocol::projection::AgentResourceSnapshot {
            snapshot_id: U64::ZERO,
            stream_generation: U64::ZERO,
            cursor: U64::ZERO,
            resources: Vec::new(),
            continue_after: Nullable::null(),
        })
        .agent_instances;
    runtime.session().announce_instance(summary(2));

    // The view was subscribed before either, so both are in its stream.
    let mut events = Vec::new();
    while let Some(event) = next_announcement(&mut view).await {
        events.push(event);
        if events.len() == 2 {
            break;
        }
    }
    assert_eq!(events.len(), 2, "both announcements reach the view");
    assert!(events[0].sequence.get() < events[1].sequence.get());
    assert_eq!(events[0].session_id, session());
    assert_eq!(resynchronised.instances, vec![summary(1)]);
    assert_eq!(
        apply(&resynchronised, &events),
        vec![summary(1), summary(2)],
        "each instance once"
    );

    // An instance that ends leaves the list, and a view applying its end drops it.
    let mut ended = summary(1);
    ended.ended_at = Nullable::some(TimestampMs::new(9));
    runtime.session().announce_instance(ended);
    let last = next_announcement(&mut view)
        .await
        .expect("the end reaches the view");
    events.push(last);
    let now = runtime.session().agent_instances();
    assert_eq!(now.instances, vec![summary(2)]);
    assert_eq!(apply(&resynchronised, &events), vec![summary(2)]);
    assert_eq!(apply(&now, &events), vec![summary(2)]);
}

/// KR-REQ-12.07: the watch ends an adopted program that exited at its next tick while another
/// program's image is still being read, since an identification runs on a thread of its own and
/// no tick waits for it; and a session that closes meanwhile ends every adoption, after which that
/// identification records nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kr_req_12_07_a_slow_identification_holds_no_end_and_adopts_nothing_after_the_close() {
    let setup = Setup::new();
    let first = setup.start();
    let told = setup.adopt(&Setup::foreground(&first, Vec::new()));
    assert_eq!(told.len(), 1, "the first program is adopted");
    let first_instance = told[0].application_instance_id;

    let second = setup.start();
    let second_process = second.process.clone();
    let (arrived, release) = setup.adoptions.pause_before_reading();
    let adoptions = Arc::new(setup.adoptions);
    let foreground = Setup::foreground(&second, Vec::new());
    let group = foreground.group;
    let watching = tokio::spawn(kr_worker::broker::adoption::watch_foreground(
        Arc::clone(&adoptions),
        kr_worker::lifecycle::Activity::new(),
        move || Some(Some(group)),
        move || Some(Some(foreground.clone())),
    ));
    tokio::task::spawn_blocking(move || arrived.recv_timeout(LIVENESS))
        .await
        .expect("joined")
        .expect("the second program's image read is reached");

    first.end();
    let ended = tokio::time::timeout(Duration::from_secs(2), async {
        while setup.broker.binding_state(first_instance).is_ok() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(
        ended.is_ok(),
        "the first program's end is found while the second's image is being read"
    );

    let closed = adoptions.close();
    assert!(
        closed.is_empty(),
        "nothing else was adopted when the session closed: {closed:?}"
    );
    release.send(()).expect("the reading is let go");
    tokio::time::timeout(LIVENESS, watching)
        .await
        .expect("the watch ends with the session")
        .expect("joined");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        adoptions.adopted(&second_process),
        None,
        "an identification that finished after the close records nothing"
    );
    second.end();
}

/// How long after its latest traffic a session counts as one nothing is happening in.
const QUIET_AFTER: Duration = Duration::from_secs(4);

/// How many intervals a quiet session is watched for.
const QUIET_INTERVALS: u32 = 16;

/// The most foreground reads a quiet session may make in [`QUIET_INTERVALS`]: one in four.
const QUIET_READS: usize = 4;

/// A session whose one view holds the input lease, and the view's own delivery stream.
struct Typing {
    runtime: Arc<kr_worker::runtime::SessionRuntime>,
    epoch: u64,
    sequence: u64,
    _view: kr_worker::output::OutputStream,
}

impl Typing {
    /// Starts a session whose root shell runs `shell`, with a view that can type into it.
    fn start(host: &kr_ipc::testing::TempHost, shell: kr_worker::pty::ShellCommand) -> Self {
        let (runtime, view) = open_session(
            host,
            shell,
            &[
                kr_protocol::attachment::AttachmentCapability::ObserveTerminal,
                kr_protocol::attachment::AttachmentCapability::Input,
            ],
        );
        let epoch = {
            let mut session = runtime.session();
            session
                .acquire_input(
                    VIEW,
                    kr_protocol::ids::ConnectionId::new(kr_ipc::new_uuid()),
                    None,
                )
                .expect("takes the lease");
            session.lease().epoch.get()
        };
        Self {
            runtime,
            epoch,
            sequence: 0,
            _view: view,
        }
    }

    /// Types `bytes` into the terminal, as the view holding the lease does.
    fn type_in(&mut self, bytes: &[u8]) {
        self.runtime
            .session()
            .write_input(
                VIEW,
                self.epoch,
                self.sequence,
                bytes,
                None,
                std::time::Instant::now(),
            )
            .expect("the input is accepted");
        self.sequence += 1;
        self.runtime.flush_input();
    }

    /// How many times the terminal's foreground has been read.
    fn reads(&self) -> usize {
        self.runtime.session().foreground_reads().len()
    }

    /// Asserts that the session reads its foreground on no more than one interval in four over the
    /// next [`QUIET_INTERVALS`] intervals.
    ///
    /// From [`QUIET_AFTER`] on, the watch waits about a second and more between looks, a quarter of
    /// the time since the traffic, each wait longer than the one before, so it reads at most four
    /// times in these sixteen intervals; a watch on a clock reads on every interval. The window is
    /// fixed by the times the session recorded for its reads, so when this task wakes to count them
    /// changes nothing.
    async fn quiet(&self, what: &str) {
        let from = std::time::Instant::now();
        let until = from + kr_worker::broker::adoption::WATCH_INTERVAL * QUIET_INTERVALS;
        tokio::time::sleep_until(until.into()).await;
        let read = self
            .runtime
            .session()
            .foreground_reads()
            .into_iter()
            .filter(|at| *at > from && *at <= until)
            .count();
        assert!(
            read <= QUIET_READS,
            "{what} reads its foreground on no more than one interval in four: {read} reads in \
             {QUIET_INTERVALS} intervals"
        );
    }

    /// Closes the session and waits for it to have closed.
    async fn close(self) {
        let (_, gate) = self
            .runtime
            .close(kr_protocol::session::ClosureReason::CloseRequested);
        gate.release();
        tokio::time::timeout(LIVENESS, self.runtime.wait_closed())
            .await
            .expect("the session closes");
    }
}

/// Waits up to `limit` for `condition` to hold, and says whether it held by then.
///
/// A condition first seen to hold after the deadline counts as not holding by it, however late
/// this task was woken to look: a bound is a bound on when it held, not on when it was checked.
async fn within(limit: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        if condition() {
            return tokio::time::Instant::now() <= deadline;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The system's monotonic clock, read the same way here and in the stand-in, so that a time one
/// process records can be compared with a time the other does.
fn monotonic() -> Duration {
    let now = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    Duration::new(
        u64::try_from(now.tv_sec).expect("a time after the clock's start"),
        u32::try_from(now.tv_nsec).expect("a fraction of a second"),
    )
}

/// KR-REQ-12.07: a session nothing is happening in does not read its terminal's
/// foreground on every interval. The watch looks often while the root shell starts and after the
/// session's own input and output, and less and less often the longer nothing happens.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_idle_session_does_not_read_its_foreground_on_every_interval() {
    let setup = Setup::new();
    let mut typing = Typing::start(&setup.host, kr_worker::testing::posix_script("exec cat"));
    // With the producer of the session's application following every look, which adds no read.
    let producer = kr_worker::application::Producer::new(Arc::downgrade(&typing.runtime));
    let adoptions = Arc::new(setup.adoptions.following(producer, agents()));
    let watching = tokio::spawn(kr_worker::broker::adoption::watch(
        Arc::clone(&adoptions),
        Arc::downgrade(&typing.runtime),
    ));

    tokio::time::sleep(QUIET_AFTER).await;
    typing
        .quiet("a session nothing has happened in since its shell started")
        .await;

    // Its own input, and the output that comes of it, ask the watch to look again.
    let before = typing.reads();
    typing.type_in(b"kr-adoption-marker\n");
    assert!(
        within(Duration::from_secs(2), || typing.reads() > before).await,
        "the session's traffic asks the watch to look"
    );
    tokio::time::sleep(QUIET_AFTER).await;
    typing
        .quiet("the same session once its traffic has settled")
        .await;

    let _ = adoptions.close();
    tokio::time::timeout(LIVENESS, watching)
        .await
        .expect("the watch ends with the session's adoptions")
        .expect("joined");
    typing.close().await;
}

/// KR-REQ-12.07: a program the root shell starts from a line typed into the session, which the
/// integration did not launch, is found by the watch within two seconds of running and adopted,
/// its end is found within two seconds of its exit, and the session is quiet again after that. The
/// shell asks nothing, as a shell without the integration does, and runs the program as a job of
/// its own in the foreground, which neither reads nor writes the terminal.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kr_req_12_07_the_watch_adopts_a_program_the_root_shell_starts_from_a_typed_line() {
    adopts_from_a_typed_line("").await;
}

/// KR-REQ-12.07: the same when the line keeps the root shell busy for four seconds before it
/// starts the program, with the root shell's own group holding the terminal and nothing written:
/// the watch looks less often by then, and still finds the program within two seconds of running.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kr_req_12_07_the_watch_adopts_a_program_a_typed_line_starts_after_a_silent_delay() {
    adopts_from_a_typed_line("delay=$(sleep 4); ").await;
}

/// Types a line into a POSIX shell with job control that runs `before` and then the stand-in, and
/// holds the watch to its bounds.
async fn adopts_from_a_typed_line(before: &str) {
    let setup = Setup::new();
    let running = setup.host.root().join("running");
    let mut shell = kr_worker::testing::posix_script(&format!(
        "set -m; read line; {before}\"$KR_ADOPTION_PROGRAM\" --exact the_stand_in_program \
         --test-threads 1 </dev/null >/dev/null 2>&1; read line"
    ));
    shell.environment.extend([
        (
            "KR_ADOPTION_PROGRAM".to_owned(),
            setup.program.display().to_string(),
        ),
        (STAND_IN.to_owned(), "60".to_owned()),
        (STAND_IN_RUNNING.to_owned(), running.display().to_string()),
    ]);
    let mut typing = Typing::start(&setup.host, shell);
    let (arrived, release) = setup.adoptions.pause_before_reading();
    // Waiting before the program can start, so the moment the watch reaches it is taken as it
    // happens rather than whenever this test next looks.
    let reached = tokio::task::spawn_blocking(move || {
        arrived.recv_timeout(LIVENESS).ok().map(|()| monotonic())
    });
    let adoptions = Arc::new(setup.adoptions);
    let watching = tokio::spawn(kr_worker::broker::adoption::watch(
        Arc::clone(&adoptions),
        Arc::downgrade(&typing.runtime),
    ));
    tokio::time::sleep(QUIET_AFTER).await;

    typing.type_in(b"\n");
    let mut said = None;
    assert!(
        within(LIVENESS, || {
            said = std::fs::read_to_string(&running).ok().and_then(|text| {
                let (pid, started) = text.trim().split_once(' ')?;
                Some((pid.parse::<u32>().ok()?, started.parse::<u64>().ok()?))
            });
            said.is_some()
        })
        .await,
        "the root shell starts the program"
    );
    let (pid, started) = said.expect("the program says it is running");
    let started = Duration::from_nanos(started);
    let reached = reached
        .await
        .expect("joined")
        .expect("the watch reaches the program");
    let took = reached.saturating_sub(started);
    println!("the watch reached the program {took:?} after it started running");
    assert!(
        took <= Duration::from_secs(2),
        "the watch reaches the program within two seconds of it running: {took:?}"
    );
    // Let go, unless it has already gone on by itself.
    let _ = release.send(());
    let process = kr_ipc::identity::process_start_identity(pid).expect("the program is identified");
    assert!(
        within(LIVENESS, || adoptions.adopted(&process).is_some()).await,
        "the program is adopted"
    );
    let instance = adoptions.adopted(&process).expect("adopted");
    assert!(
        !setup.broker.holds_process(&process),
        "with no process record behind it"
    );

    let _ = rustix::process::kill_process(
        rustix::process::Pid::from_raw(i32::try_from(pid).expect("an identifier"))
            .expect("a process"),
        rustix::process::Signal::TERM,
    );
    assert!(
        within(Duration::from_secs(2), || setup
            .broker
            .binding_state(instance)
            .is_err())
        .await,
        "its end is found within two seconds of its exit"
    );
    assert_eq!(adoptions.adopted(&process), None);

    // The root shell has the terminal back and waits for its next line.
    tokio::time::sleep(QUIET_AFTER).await;
    typing
        .quiet("a session whose adopted program has ended")
        .await;

    let _ = adoptions.close();
    tokio::time::timeout(LIVENESS, watching)
        .await
        .expect("the watch ends with the session's adoptions")
        .expect("joined");
    typing.close().await;
}

/// A POSIX shell with job control that waits for a line, runs `command` as a foreground job with
/// the terminal closed to it, and waits for another.
fn job_shell(
    setup: &Setup,
    command: &str,
    more: &[(&str, String)],
) -> kr_worker::pty::ShellCommand {
    let mut shell = kr_worker::testing::posix_script(&format!(
        "set -m; read line; {command} </dev/null >/dev/null 2>&1; read line"
    ));
    shell.environment.extend([
        (
            "KR_ADOPTION_PROGRAM".to_owned(),
            setup.program.display().to_string(),
        ),
        (STAND_IN.to_owned(), "60".to_owned()),
    ]);
    shell.environment.extend(
        more.iter()
            .map(|(name, value)| ((*name).to_owned(), value.clone())),
    );
    shell
}

/// Waits until what the producer publishes satisfies `held`, and returns it.
async fn application_where(
    producer: &kr_worker::application::Producer,
    held: impl FnMut(&kr_worker::application::Application) -> bool,
) -> kr_worker::application::Application {
    tokio::time::timeout(LIVENESS, producer.wait_for(held))
        .await
        .expect("the application becomes what was expected")
}

/// The program the root shell runs from a typed line is the session's application
/// for as long as it holds the terminal, named as a person knows it and with no state of its own
/// (the worker does not know what it is doing), and the root shell at its prompt is no
/// application and is ready.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_program_holding_the_terminal_is_the_application_until_the_prompt_returns() {
    use kr_protocol::session::ApplicationState;

    let setup = Setup::new();
    let running = setup.host.root().join("running");
    let shell = job_shell(
        &setup,
        "\"$KR_ADOPTION_PROGRAM\" --exact the_stand_in_program --test-threads 1",
        &[(STAND_IN_RUNNING, running.display().to_string())],
    );
    let mut typing = Typing::start(&setup.host, shell);
    let producer = kr_worker::application::Producer::new(Arc::downgrade(&typing.runtime));
    let adoptions = Arc::new(setup.adoptions.following(Arc::clone(&producer), agents()));
    let watching = tokio::spawn(kr_worker::broker::adoption::watch(
        Arc::clone(&adoptions),
        Arc::downgrade(&typing.runtime),
    ));
    assert_eq!(
        typing.runtime.session().summary().application_state.0,
        Some(ApplicationState::ShellReady),
        "a shell at its prompt is ready"
    );

    typing.type_in(b"\n");
    assert!(
        within(LIVENESS, || typing
            .runtime
            .session()
            .summary()
            .application_state
            .0
            .is_none())
        .await,
        "a program holding the terminal has no state of its own"
    );
    let program = application_where(&producer, |held| held.name.is_some()).await;
    assert_eq!(program.name.as_deref(), Some("claude"));
    assert_eq!(program.state, None);
    assert_eq!(
        typing.runtime.session().summary().application.as_deref(),
        Some("claude"),
        "the session's summary names the program that holds the terminal"
    );

    let pid = std::fs::read_to_string(&running)
        .expect("the program says it is running")
        .split_whitespace()
        .next()
        .and_then(|pid| pid.parse::<i32>().ok())
        .expect("its process identifier");
    let _ = rustix::process::kill_process(
        rustix::process::Pid::from_raw(pid).expect("a process"),
        rustix::process::Signal::TERM,
    );
    let back = application_where(&producer, |held| held.name.is_none()).await;
    assert_eq!(back.state, Some(ApplicationState::ShellReady));
    assert_eq!(
        typing.runtime.session().summary().application,
        None,
        "and names none once the prompt is back"
    );
    assert_eq!(
        typing.runtime.session().summary().application_state.0,
        Some(ApplicationState::ShellReady),
        "and the prompt returning is the session's state again"
    );

    let _ = adoptions.close();
    tokio::time::timeout(LIVENESS, watching)
        .await
        .expect("the watch ends with the session's adoptions")
        .expect("joined");
    typing.close().await;
}

/// A program that is a wrapper until it execs is named for what it is when each look
/// finds it, and the name follows the exec: the application is the wrapper while it runs and the
/// program once it has replaced it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wrapper_that_execs_the_program_names_the_program_after_the_exec() {
    let setup = Setup::new();
    let go = setup.host.root().join("go");
    let shell = job_shell(
        &setup,
        "sh -c 'while [ ! -e \"$KR_ADOPTION_GO\" ]; do sleep 0.05; done; exec \"$KR_ADOPTION_PROGRAM\" \
         --exact the_stand_in_program --test-threads 1'",
        &[("KR_ADOPTION_GO", go.display().to_string())],
    );
    let mut typing = Typing::start(&setup.host, shell);
    let producer = kr_worker::application::Producer::new(Arc::downgrade(&typing.runtime));
    let adoptions = Arc::new(setup.adoptions.following(Arc::clone(&producer), agents()));
    let watching = tokio::spawn(kr_worker::broker::adoption::watch(
        Arc::clone(&adoptions),
        Arc::downgrade(&typing.runtime),
    ));

    typing.type_in(b"\n");
    let wrapper = application_where(&producer, |held| held.name.is_some()).await;
    assert_ne!(
        wrapper.name.as_deref(),
        Some("claude"),
        "while the wrapper runs, it is what holds the terminal, whatever its interpreter is called"
    );

    std::fs::write(&go, b"").expect("lets the wrapper exec");
    let program = application_where(&producer, |held| held.name.as_deref() == Some("claude")).await;
    assert_eq!(program.state, None);

    let _ = adoptions.close();
    tokio::time::timeout(LIVENESS, watching)
        .await
        .expect("the watch ends with the session's adoptions")
        .expect("joined");
    typing.close().await;
}

/// When the shell's integration answered for exactly one command of the line and
/// the foreground program is running it, as the interpreter a script names runs the script it is
/// given, that command names the application and not the interpreter. Only that shows it: a
/// program that merely reads the script, or that has replaced the command, is named for its own
/// image. A program is not named until two looks have found the same group.
///
/// The interpreter is the process's image or the file its first argument names: macOS's `/bin/sh`
/// runs as the shell the machine selects and keeps its own path as the first argument, so the image
/// alone would name every such script for the shell. The first argument is the process's own claim,
/// which is enough to name a program for display and for the sleep demand's reason, and decides
/// nothing of authority.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_command_the_integration_answered_for_names_the_program_that_runs_it() {
    use kr_worker::application::Following;

    let setup = Setup::new();
    let assistant = setup.host.root().join("assistant");
    kr_ipc::testing::place_script(&assistant, "#!/bin/sh\nsleep 60\ntrue\n");
    let answered = vec![(assistant.display().to_string(), None)];
    let typing = Typing::start(&setup.host, kr_worker::testing::posix_script("exec cat"));
    let producer = kr_worker::application::Producer::new(Arc::downgrade(&typing.runtime));
    let mut following = Following::new(Arc::clone(&producer), agents());

    // The system starts the script under the interpreter its first line names, with the script's
    // path as the interpreter's argument, so the script is what runs. One look is not a program:
    // it is published when the look after it finds the same.
    let started = setup.start_script(&assistant);
    let foreground = Setup::foreground(&started, answered.clone());
    following.look(Some(&foreground));
    assert_eq!(
        producer.application().name,
        None,
        "a program is not named on the first look that finds it"
    );
    let named = look_until_named(&mut following, &producer, &foreground);
    assert_eq!(
        named, "assistant",
        "the script the interpreter was given names it, not the interpreter"
    );
    assert_eq!(
        producer.held_holder(),
        kr_worker::application::Holder::Program {
            name: Some("assistant".to_owned()),
            group: foreground.group,
        },
        "the group of the program is published beside its name"
    );
    following.look(None);
    producer.settle();
    assert_eq!(producer.application().name, None);
    assert_eq!(
        producer.held_holder(),
        kr_worker::application::Holder::Shell,
        "no group stays published once the shell holds the terminal"
    );
    started.end();

    // The same script given to its interpreter as a path relative to the directory it works in,
    // as `./assistant` is typed: the leader's own directory is where that path leads.
    let started = setup.start_interpreter("/bin/sh", "assistant");
    let foreground = Setup::foreground(&started, answered.clone());
    let named = look_until_named(&mut following, &producer, &foreground);
    assert_eq!(
        named, "assistant",
        "a script given by a relative path is the one that runs"
    );
    following.look(None);
    producer.settle();
    started.end();

    // A program that has the script among its arguments and is another program: `tail` reads the
    // script and runs nothing of it.
    let watcher = setup.host.root().join("watcher");
    std::fs::write(&watcher, "#!/bin/sh\nexec tail -f \"$0\"\n").expect("the script tail reads");
    let mut tail = Command::new("tail");
    tail.arg("-f").arg(&watcher);
    let started = setup.spawn_in_a_group(tail);
    let foreground = Setup::foreground(&started, vec![(watcher.display().to_string(), None)]);
    let named = look_until_named(&mut following, &producer, &foreground);
    assert_eq!(
        named, "tail",
        "a program that is given the script's path to read is not the script"
    );
    following.look(None);
    producer.settle();
    started.end();

    // The same command, answered for a line whose program has since replaced it: nothing the
    // program is running names the command, so the image does.
    let started = setup.start();
    let foreground = Setup::foreground(&started, answered);
    let replaced = look_until_named(&mut following, &producer, &foreground);
    assert_ne!(
        replaced, "assistant",
        "a program that is not running the command the line named is not named for it"
    );
    started.end();
    typing.close().await;
}

/// The shell's report of the line accepted at prompt generation `generation` and its question for
/// `script`, as the hooks make them, taken by the session the way its hook takes them.
fn the_shell_runs(typing: &Typing, generation: u64, script: &Path) {
    let mut session = typing.runtime.session();
    let session_id = session.id();
    let prompt_generation = kr_protocol::root::PromptGeneration::new(generation);
    session.feed_command_block(kr_protocol::root::RootCommandBlockParams {
        session_id,
        prompt_generation,
        command: script.display().to_string(),
        started_at_ms: kr_ipc::now_ms(),
        duration_ms: Nullable(None),
        exit_status: Nullable(None),
        cwd: "/".to_owned(),
        cwd_revision: kr_protocol::root::CwdRevision::new(1),
    });
    session.feed_command_resolve(kr_protocol::root::RootCommandResolveParams {
        session_id,
        prompt_generation,
        argv: vec![script.display().to_string()],
        executable: script.display().to_string(),
        interactive: true,
        cwd: "/".to_owned(),
        cwd_revision: kr_protocol::root::CwdRevision::new(1),
    });
}

/// What the session reads as its foreground, with the process group of `started`.
fn the_sessions_foreground(typing: &Typing, started: &Started) -> Foreground {
    let read = typing
        .runtime
        .session()
        .foreground()
        .expect("the foreground is read");
    Foreground {
        group: i32::try_from(started.child.id()).expect("a process identifier"),
        ..read
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn privacy_forgets_a_script_while_it_still_holds_the_terminal() {
    use kr_worker::application::{Following, Producer};
    use kr_worker::privacy::PrivacyGeneration;

    let setup = Setup::new();
    let script = setup.host.root().join("assistant");
    kr_ipc::testing::place_script(&script, "#!/bin/sh\nsleep 60\ntrue\n");
    let typing = Typing::start(&setup.host, kr_worker::testing::posix_script("exec cat"));
    let producer = Producer::new(Arc::downgrade(&typing.runtime));
    let mut following = Following::new(Arc::clone(&producer), agents());
    the_shell_runs(&typing, 1, &script);
    let started = setup.start_script(&script);
    let original = the_sessions_foreground(&typing, &started);
    let image = look_until_named(
        &mut following,
        &producer,
        &Foreground {
            answered: Vec::new(),
            ..original.clone()
        },
    );
    assert_ne!(image, "assistant");
    look_until_name(&mut following, &producer, &original, |name| {
        name == "assistant"
    });
    let cleared = application_where(&producer, |current| current.name.is_none());
    tokio::pin!(cleared);
    tokio::select! {
        biased;
        _ = &mut cleared => panic!("the program has a name"),
        () = std::future::ready(()) => {}
    }
    for generation in 1..=3 {
        {
            let mut session = typing.runtime.session();
            let next = PrivacyGeneration::new(generation);
            if generation == 2 {
                session.disable_privacy(next).expect("off");
            } else {
                session.enable_privacy(next, &mut []).expect("on");
            }
            assert_eq!(
                session.summary().application,
                None,
                "old name in live summary"
            );
            let held = typing.runtime.published().answer(typing.runtime.input());
            assert_eq!(held.summary.application, None, "old name in held summary");
            assert_eq!(producer.application().name, None);
        }
        if generation == 1 {
            assert_eq!(cleared.as_mut().await.name, None);
        }
        // A delayed look still holds the exact answer, group and process from before the change.
        following.look(Some(&original));
        following.look(Some(&original));
        producer.settle();
        assert_eq!(producer.application().name, None);
        let now = the_sessions_foreground(&typing, &started);
        assert!(now.private);
        following.look(Some(&now));
        producer.settle();
        assert_eq!(producer.application().name, None);
        following.look(Some(&now));
        producer.settle();
        assert_eq!(producer.application().name.as_deref(), Some(image.as_str()));
        assert_eq!(
            typing.runtime.session().summary().application.as_deref(),
            Some(image.as_str())
        );
        assert_eq!(
            typing.runtime.published().latest().application.as_deref(),
            Some(image.as_str())
        );
    }
    typing
        .runtime
        .session()
        .disable_privacy(PrivacyGeneration::new(4))
        .expect("off again");
    let resumed = typing
        .runtime
        .session()
        .command_records_resumed_at()
        .expect("resumed");
    assert!(within(LIVENESS, || kr_ipc::now_ms() > resumed).await);
    the_shell_runs(&typing, 2, &script);
    let fresh = the_sessions_foreground(&typing, &started);
    assert_eq!(original.answered, fresh.answered);
    assert!(!fresh.private);
    following.look(Some(&original));
    following.look(Some(&fresh));
    producer.settle();
    assert_eq!(producer.application().name, None);
    following.look(Some(&fresh));
    producer.settle();
    assert_eq!(producer.application().name.as_deref(), Some("assistant"));
    // No enabling accounts for this release. Refuse it and withhold the earlier name.
    typing
        .runtime
        .session()
        .disable_privacy(PrivacyGeneration::new(6))
        .expect_err("unexplained release");
    assert_eq!(typing.runtime.session().privacy().generation().get(), 4);
    let resumed = the_sessions_foreground(&typing, &started);
    assert!(resumed.answered.is_empty());
    following.look(Some(&fresh));
    following.look(Some(&fresh));
    producer.settle();
    assert_eq!(producer.application().name, None);
    assert_eq!(look_until_named(&mut following, &producer, &resumed), image);
    started.end();
    typing.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_delayed_publication_cannot_restore_a_private_name() {
    use kr_worker::application::{Holder, Producer};
    use kr_worker::privacy::PrivacyGeneration;

    let setup = Setup::new();
    let typing = Typing::start(&setup.host, kr_worker::testing::posix_script("exec cat"));
    let producer = Producer::new(Arc::downgrade(&typing.runtime));
    let (arrived, resume) = producer.pause_before_the_send();
    producer.observe_holder(Holder::Program {
        name: Some("assistant".to_owned()),
        group: 42,
    });
    tokio::time::timeout(LIVENESS, arrived)
        .await
        .expect("bounded")
        .expect("before send");
    {
        let mut session = typing.runtime.session();
        assert_eq!(session.summary().application.as_deref(), Some("assistant"));
        session
            .enable_privacy(PrivacyGeneration::new(1), &mut [])
            .expect("on");
        session
            .disable_privacy(PrivacyGeneration::new(2))
            .expect("off");
    }
    resume.send(()).expect("resume publication");
    producer.settle();
    assert_eq!(
        producer.application().name,
        None,
        "late publication restored name"
    );
    producer.observe_broker(true, false);
    producer.settle();
    assert_eq!(typing.runtime.session().summary().application, None);
    assert_eq!(producer.application().name, None);
    typing.close().await;
}

/// While the session keeps no content, the answers the shell gave for a line name no program: a
/// script started under privacy mode is named by its image, in the session's summary as well, and
/// it stays named so when it still holds the terminal after privacy mode is off. The answers still
/// serve the adoption's bypass, in memory.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_script_started_under_privacy_mode_is_named_by_its_image() {
    use kr_worker::application::Following;
    use kr_worker::privacy::PrivacyGeneration;

    let setup = Setup::new();
    let assistant = setup.host.root().join("assistant");
    kr_ipc::testing::place_script(&assistant, "#!/bin/sh\nsleep 60\ntrue\n");
    let typing = Typing::start(&setup.host, kr_worker::testing::posix_script("exec cat"));
    let producer = kr_worker::application::Producer::new(Arc::downgrade(&typing.runtime));
    let mut following = Following::new(Arc::clone(&producer), agents());

    // The control: with privacy mode off, the script the line named names the program.
    the_shell_runs(&typing, 1, &assistant);
    let started = setup.start_script(&assistant);
    let foreground = the_sessions_foreground(&typing, &started);
    assert!(!foreground.private, "the line is kept: its answers name");
    let named = look_until_named(&mut following, &producer, &foreground);
    assert_eq!(
        named, "assistant",
        "the control: the answered script is named"
    );
    following.look(None);
    producer.settle();
    started.end();

    // Under privacy mode the same kind of line is named by its image, and its answers stay for
    // the adoption's bypass.
    typing
        .runtime
        .session()
        .enable_privacy(PrivacyGeneration::new(1), &mut [])
        .expect("privacy mode turns on");
    the_shell_runs(&typing, 2, &assistant);
    let started = setup.start_script(&assistant);
    let private = the_sessions_foreground(&typing, &started);
    let path = assistant.display().to_string();
    assert!(
        private.private,
        "a line accepted under privacy mode is private"
    );
    assert_eq!(
        private
            .answered
            .iter()
            .map(|(path, _)| path.as_str())
            .collect::<Vec<_>>(),
        [path.as_str()],
        "its answer is still given to the adoption"
    );
    // The adoption of a program that holds the terminal on that line still takes the bypass the
    // line was answered with: the stand-in is the program, under the path the shell named.
    let stand_in = setup.start();
    let mut adopting = Setup::foreground(
        &stand_in,
        vec![(setup.program.display().to_string(), private.answered[0].1)],
    );
    adopting.private = true;
    let told = setup.adopt(&adopting);
    assert_eq!(told.len(), 1, "the stand-in is adopted: {told:?}");
    assert!(
        private.answered[0].1.is_some(),
        "the session answered the line with a reason"
    );
    assert_eq!(
        told[0].bypass.as_ref(),
        private.answered[0].1.as_ref(),
        "the adoption carries the bypass the private line was answered with"
    );
    stand_in.end();
    let image = look_until_named(
        &mut following,
        &producer,
        &Foreground {
            answered: Vec::new(),
            ..private.clone()
        },
    );
    // The shell holds the terminal between the two readings, so no earlier name stands in the
    // second.
    following.look(None);
    producer.settle();
    let under_privacy = look_until_named(&mut following, &producer, &private);
    assert_eq!(
        under_privacy, image,
        "under privacy mode the script is named by its image"
    );
    following.look(None);
    producer.settle();

    // The script still holds the terminal after privacy mode is off: the line was left out, so
    // its answer still names nothing.
    typing
        .runtime
        .session()
        .disable_privacy(PrivacyGeneration::new(2))
        .expect("privacy mode turns off");
    let after = the_sessions_foreground(&typing, &started);
    assert!(after.private, "the line that was left out is still private");
    let later = look_until_named(&mut following, &producer, &after);
    producer.settle();
    started.end();
    let recorded = typing.runtime.session().summary().application;
    // The row of its own that the journal keeps the application's name in, read from the same
    // database.
    let stored: Vec<u8> =
        rusqlite::Connection::open(setup.host.environment().journal_database(session()))
            .expect("the session's journal opens")
            .query_row("SELECT application FROM session_application", [], |row| {
                row.get(0)
            })
            .expect("the journal holds the application's row");
    let journaled: String =
        kr_cbor::from_canonical_slice(&stored, &kr_cbor::Limits::DEFAULT).expect("a stored name");
    typing.close().await;
    assert_ne!(
        later, "assistant",
        "the script is not named by its own file name"
    );
    assert_eq!(
        later, image,
        "after privacy mode is off it is still named by its image"
    );
    assert_eq!(
        recorded.as_deref(),
        Some(image.as_str()),
        "the session's record holds the image's name"
    );
    assert_eq!(journaled, image, "the journal's row holds the image's name");
}

/// A shell that is not yet running the script the line named, and then execs the interpreter on
/// it, is named for the script once it runs it: the process and its image are the same before and
/// after, and the look before the exec found the script not running.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_shell_that_execs_the_script_the_line_named_is_named_for_it_once_it_runs_it() {
    use kr_worker::application::Following;

    let setup = Setup::new();
    let go = setup.host.root().join("go");
    let assistant = setup.host.root().join("assistant");
    kr_ipc::testing::place_script(&assistant, "#!/bin/sh\nsleep 60\ntrue\n");
    let typing = Typing::start(&setup.host, kr_worker::testing::posix_script("exec cat"));
    let producer = kr_worker::application::Producer::new(Arc::downgrade(&typing.runtime));
    let mut following = Following::new(Arc::clone(&producer), agents());

    let mut command = Command::new("/bin/sh");
    command.arg("-c").arg(format!(
        "while [ ! -e '{}' ]; do sleep 0.05; done; exec /bin/sh '{}'",
        go.display(),
        assistant.display()
    ));
    let started = setup.spawn_in_a_group(command);
    let foreground = Setup::foreground(&started, vec![(assistant.display().to_string(), None)]);
    let before = look_until_name(&mut following, &producer, &foreground, |_| true);
    assert_ne!(
        before, "assistant",
        "a shell that is not running the script the line named is not named for it"
    );

    std::fs::write(&go, b"").expect("lets the shell exec the script");
    let after = look_until_name(&mut following, &producer, &foreground, |name| {
        name == "assistant"
    });
    assert_eq!(after, "assistant", "the script it runs now names it");
    started.end();
    typing.close().await;
}

/// A table of processes in which every process is a direct child of one program: the hook of an
/// agent that runs in the foreground, with no shell between.
struct ChildrenOf(ProcessStartIdentity);

impl kr_worker::signals::Processes for ChildrenOf {
    fn parent(&self, _child: &ProcessStartIdentity) -> Option<ProcessStartIdentity> {
        Some(self.0.clone())
    }

    fn is_shell(&self, _process: &ProcessStartIdentity) -> bool {
        false
    }
}

/// What the journal's queue holds, oldest first, and empties it; at most sixteen are read.
fn queued_changes(
    notices: &kr_worker::notices::SessionNotices,
) -> Vec<kr_protocol::signal::AgentSignalChange> {
    let mut changes = Vec::new();
    for _ in 0..16 {
        let Some((kr_protocol::attention::SessionEventNotice::AgentSignal(notice), _)) =
            notices.front()
        else {
            break;
        };
        changes.push(notice.change);
        notices.taken();
    }
    changes
}

/// The record of an agent that waits ends when the session's look at the foreground finds the
/// agent's process gone, with no signal after it, and not before: a look at a foreground whose
/// leader cannot be read ends no record, since a program that cannot be read has not been shown to
/// have left. The ended row follows the wait's own.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_end_of_the_agent_process_ends_its_record_at_the_next_look_of_the_session() {
    use kr_protocol::signal::{
        AgentSignalChange, AgentSignalSetParams, AgentSignalState, SignalAgent,
    };
    use kr_worker::application::Following;
    use kr_worker::signals::{Agents, Arrival, Look};

    let setup = Setup::new();
    let typing = Typing::start(&setup.host, kr_worker::testing::posix_script("exec cat"));
    let producer = kr_worker::application::Producer::new(Arc::downgrade(&typing.runtime));
    let notices = Arc::new(kr_worker::notices::SessionNotices::default());
    let agents = Arc::new(Agents::new(
        Arc::clone(&notices),
        Arc::new(kr_ipc::clock::SystemSharedClock),
    ));
    let mut following = Following::new(Arc::clone(&producer), Arc::clone(&agents));

    let started = setup.start();
    let foreground = Setup::foreground(&started, Vec::new());
    let hook = kr_ipc::identity::current_process_start_identity().expect("a process identity");
    let counted = agents.signal(
        &ChildrenOf(started.process.clone()),
        Arrival {
            caller: &hook,
            look: Look::Program(&started.process),
            product: None,
            terminal: false,
        },
        &AgentSignalSetParams {
            session_id: session(),
            agent: SignalAgent::ClaudeCode,
            state: AgentSignalState::Blocked,
            source: Digest256::from_bytes([1; 32]),
            key: Nullable::some(Digest256::from_bytes([2; 32])),
        },
    );
    assert!(counted, "the hook of the foreground program counts");
    assert!(agents.holds_records());

    following.look(Some(&foreground));
    assert!(
        agents.holds_records(),
        "a look that finds the program still in the foreground keeps its record"
    );

    started.end();
    following.look(Some(&foreground));
    assert!(
        agents.holds_records(),
        "a foreground whose leader cannot be read ends no record"
    );

    following.look(None);
    assert!(
        !agents.holds_records(),
        "the look that finds the shell in the foreground ends the record of the program that left"
    );
    assert_eq!(
        queued_changes(&notices),
        [AgentSignalChange::Waiting, AgentSignalChange::Ended]
    );
    typing.close().await;
}

/// What a session publishes of the agent's wait falls back at the look after the wait's lease has
/// ended, with the program still in the foreground and no signal after the wait's own.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_state_a_session_publishes_falls_at_the_look_after_a_wait_lease_ends() {
    use kr_ipc::clock::ManualSharedClock;
    use kr_protocol::session::ApplicationState;
    use kr_protocol::signal::{AgentSignalSetParams, AgentSignalState, SignalAgent};
    use kr_worker::application::Following;
    use kr_worker::signals::{Agents, Arrival, Look, WAIT_LEASE_MS};

    let setup = Setup::new();
    let typing = Typing::start(&setup.host, kr_worker::testing::posix_script("exec cat"));
    let producer = kr_worker::application::Producer::new(Arc::downgrade(&typing.runtime));
    let clock = ManualSharedClock::new();
    let agents = Arc::new(Agents::new(
        Arc::new(kr_worker::notices::SessionNotices::default()),
        Arc::new(clock.clone()),
    ));
    let mut following = Following::new(Arc::clone(&producer), Arc::clone(&agents));
    let started = setup.start();
    let foreground = Setup::foreground(&started, Vec::new());
    let hook = kr_ipc::identity::current_process_start_identity().expect("a process identity");
    let counted = agents.signal(
        &ChildrenOf(started.process.clone()),
        Arrival {
            caller: &hook,
            look: Look::Program(&started.process),
            product: None,
            terminal: false,
        },
        &AgentSignalSetParams {
            session_id: session(),
            agent: SignalAgent::ClaudeCode,
            state: AgentSignalState::Blocked,
            source: Digest256::from_bytes([1; 32]),
            key: Nullable::some(Digest256::from_bytes([2; 32])),
        },
    );
    assert!(counted, "the hook of the foreground program counts");
    producer.observe_signals(agents.reading());
    producer.settle();
    assert_eq!(
        producer.application().state,
        Some(ApplicationState::AwaitingApproval),
        "a wait that stands is published"
    );

    clock.advance(Duration::from_millis(WAIT_LEASE_MS - 1));
    following.look(Some(&foreground));
    producer.settle();
    assert_eq!(
        producer.application().state,
        Some(ApplicationState::AwaitingApproval),
        "the wait still holds one millisecond before its lease ends"
    );

    clock.advance(Duration::from_millis(1));
    following.look(Some(&foreground));
    producer.settle();
    assert!(
        agents.holds_records(),
        "the program is still in the foreground, so its record stays"
    );
    assert!(
        !matches!(
            producer.application().state,
            Some(ApplicationState::AwaitingApproval | ApplicationState::AgentBusy)
        ),
        "the look after the lease's end publishes that the wait no longer counts"
    );
    started.end();
    typing.close().await;
}

/// A look publishes what the records say when none is held, so a state that the last record gave
/// does not outlive it: the record ends at a sweep that is not the look, the session still shows its
/// state, and the next look publishes that nothing holds it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_look_publishes_the_empty_state_after_the_last_record_ended_elsewhere() {
    use kr_ipc::clock::ManualSharedClock;
    use kr_protocol::session::ApplicationState;
    use kr_protocol::signal::{AgentSignalSetParams, AgentSignalState, SignalAgent};
    use kr_worker::application::Following;
    use kr_worker::signals::{Agents, Arrival, Look};

    let setup = Setup::new();
    let typing = Typing::start(&setup.host, kr_worker::testing::posix_script("exec cat"));
    let producer = kr_worker::application::Producer::new(Arc::downgrade(&typing.runtime));
    let agents = Arc::new(Agents::new(
        Arc::new(kr_worker::notices::SessionNotices::default()),
        Arc::new(ManualSharedClock::new()),
    ));
    let mut following = Following::new(Arc::clone(&producer), Arc::clone(&agents));
    let started = setup.start();
    let foreground = Setup::foreground(&started, Vec::new());
    let hook = kr_ipc::identity::current_process_start_identity().expect("a process identity");
    let counted = agents.signal(
        &ChildrenOf(started.process.clone()),
        Arrival {
            caller: &hook,
            look: Look::Program(&started.process),
            product: None,
            terminal: false,
        },
        &AgentSignalSetParams {
            session_id: session(),
            agent: SignalAgent::ClaudeCode,
            state: AgentSignalState::Working,
            source: Digest256::from_bytes([1; 32]),
            key: Nullable::null(),
        },
    );
    assert!(counted, "the hook of the foreground program counts");
    producer.observe_signals(agents.reading());
    producer.settle();
    assert_eq!(
        producer.application().state,
        Some(ApplicationState::AgentBusy),
        "a record that works is published"
    );

    assert!(agents.sweep(Look::Empty), "the record ends at this sweep");
    assert!(!agents.holds_records(), "no record is held");
    producer.settle();
    assert_eq!(
        producer.application().state,
        Some(ApplicationState::AgentBusy),
        "nothing has published the end of the record yet"
    );

    following.look(Some(&foreground));
    producer.settle();
    assert_ne!(
        producer.application().state,
        Some(ApplicationState::AgentBusy),
        "the look publishes the empty table: no state outlives the records that gave it"
    );
    started.end();
    typing.close().await;
}

/// Two readings of the agents' records that are published in either order leave the state of the
/// newer one: a reading that was taken before the end of the last record never takes the place of
/// the reading that saw the record gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_older_of_two_readings_never_takes_the_place_of_the_newer_in_either_order() {
    use kr_ipc::clock::ManualSharedClock;
    use kr_protocol::session::ApplicationState;
    use kr_protocol::signal::{AgentSignalSetParams, AgentSignalState, SignalAgent};
    use kr_worker::signals::{Agents, Arrival, Look, Reading};

    let setup = Setup::new();
    let typing = Typing::start(&setup.host, kr_worker::testing::posix_script("exec cat"));
    let producer = kr_worker::application::Producer::new(Arc::downgrade(&typing.runtime));
    let agents = Arc::new(Agents::new(
        Arc::new(kr_worker::notices::SessionNotices::default()),
        Arc::new(ManualSharedClock::new()),
    ));
    let started = setup.start();
    let hook = kr_ipc::identity::current_process_start_identity().expect("a process identity");
    // One reading while a record works, and the reading after the sweep that ended it.
    let readings = || -> (Reading, Reading) {
        let counted = agents.signal(
            &ChildrenOf(started.process.clone()),
            Arrival {
                caller: &hook,
                look: Look::Program(&started.process),
                product: None,
                terminal: false,
            },
            &AgentSignalSetParams {
                session_id: session(),
                agent: SignalAgent::ClaudeCode,
                state: AgentSignalState::Working,
                source: Digest256::from_bytes([1; 32]),
                key: Nullable::null(),
            },
        );
        assert!(counted, "the hook of the foreground program counts");
        let older = agents.reading();
        assert!(agents.sweep(Look::Empty), "the record ends");
        (older, agents.reading())
    };
    let state = || {
        producer.settle();
        producer.application().state
    };

    // The reading that saw the record, then the reading that saw it gone.
    let (older, newer) = readings();
    assert!(
        older.order < newer.order,
        "a later reading has a later place"
    );
    producer.observe_signals(older);
    assert_eq!(
        state(),
        Some(ApplicationState::AgentBusy),
        "the reading of a record that works is published"
    );
    producer.observe_signals(newer);
    assert_ne!(
        state(),
        Some(ApplicationState::AgentBusy),
        "the reading that saw the record gone replaces it"
    );

    // The newer first: the older that arrives after it is dropped.
    let (older, newer) = readings();
    producer.observe_signals(newer);
    producer.observe_signals(older);
    assert_ne!(
        state(),
        Some(ApplicationState::AgentBusy),
        "an older reading published after a newer one changes nothing"
    );
    started.end();
    typing.close().await;
}

/// A script that execs the interpreter that runs it on another script is no longer named for the
/// script it was: the process and its image are the same before and after, and the look before
/// the exec found the script running.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_script_that_execs_its_interpreter_on_another_script_is_no_longer_named_for_itself() {
    use kr_worker::application::Following;

    let setup = Setup::new();
    let go = setup.host.root().join("go");
    let (assistant, other) = (
        setup.host.root().join("assistant"),
        setup.host.root().join("other"),
    );
    kr_ipc::testing::place_script(
        &assistant,
        format!(
            "#!/bin/sh\nwhile [ ! -e '{}' ]; do sleep 0.05; done\nexec /bin/sh '{}'\n",
            go.display(),
            other.display()
        ),
    );
    kr_ipc::testing::place_script(&other, "#!/bin/sh\nsleep 60\ntrue\n");
    let typing = Typing::start(&setup.host, kr_worker::testing::posix_script("exec cat"));
    let producer = kr_worker::application::Producer::new(Arc::downgrade(&typing.runtime));
    let mut following = Following::new(Arc::clone(&producer), agents());

    let started = setup.start_script(&assistant);
    let foreground = Setup::foreground(&started, vec![(assistant.display().to_string(), None)]);
    let before = look_until_name(&mut following, &producer, &foreground, |_| true);
    assert_eq!(before, "assistant", "the script it runs names it");

    std::fs::write(&go, b"").expect("lets the script exec another");
    let after = look_until_name(&mut following, &producer, &foreground, |name| {
        name != "assistant"
    });
    assert_ne!(
        after, "other",
        "the script the line did not name is not what names the program"
    );
    started.end();
    typing.close().await;
}

/// Looks at `foreground` until two looks in a row have found the same group and the program is
/// named, and says the name.
fn look_until_named(
    following: &mut kr_worker::application::Following,
    producer: &kr_worker::application::Producer,
    foreground: &Foreground,
) -> String {
    look_until_name(following, producer, foreground, |_| true)
}

/// Waits until the system has finished starting `child`'s program, and says it has.
///
/// A start is told to this process before the program has taken over. The child then goes through
/// three moments: it still has this process's image and argument vector; it has the new image and
/// no argument vector, until the system has written one; it has the new image and its arguments. A
/// look taken in the first two reads a program that is not the one started, and two looks that
/// agree there name the interpreter, or this test binary.
///
/// The image is read by one call, and the system changes it in the step that replaces the child's
/// memory. Once it differs from this process's own, every later read of the child's arguments reads
/// the new memory: empty until the vector is written, then all of it. So the wait is for the image
/// to differ and then for a vector that is not empty. (Reading the vector alone does not do: a read
/// is several calls to the system, and a first call made in the first moment can be followed by one
/// made in the second, which returns the start of this process's own vector.)
///
/// # Panics
///
/// Panics when the child ends before that, or has not got there within the file's guard (the child
/// is then ended).
#[cfg(target_os = "linux")]
fn started_for_good(mut child: Child) -> Child {
    let own = std::fs::read_link("/proc/self/exe").expect("the program this process runs");
    let began = std::time::Instant::now();
    loop {
        if let Some(status) = child.try_wait().expect("the program can be waited for") {
            panic!("the program ended as it started: {status}");
        }
        let replaced =
            std::fs::read_link(format!("/proc/{}/exe", child.id())).is_ok_and(|image| image != own);
        if replaced
            && std::fs::read(format!("/proc/{}/cmdline", child.id()))
                .is_ok_and(|arguments| !arguments.is_empty())
        {
            return child;
        }
        if began.elapsed() >= LIVENESS {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the program had not taken over, with its arguments, after {LIVENESS:?}");
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Looks at `foreground` until the program is named and `wanted` accepts the name, and says it.
fn look_until_name(
    following: &mut kr_worker::application::Following,
    producer: &kr_worker::application::Producer,
    foreground: &Foreground,
    wanted: impl Fn(&str) -> bool,
) -> String {
    let started = std::time::Instant::now();
    loop {
        following.look(Some(foreground));
        match producer.application().name {
            Some(name) if wanted(&name) => return name,
            Some(name) => {
                assert!(
                    started.elapsed() < LIVENESS,
                    "the program was still named {name:?} after {LIVENESS:?}"
                );
            }
            None => assert!(
                started.elapsed() < LIVENESS,
                "no program was named within {LIVENESS:?}"
            ),
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// KR-REQ-12.07: the invocation the shell's integration asks about and a command it reports
/// starting each ask the watch to look, without any input or output, and a command's end does not.
/// A program a line runs is looked for as the line starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kr_req_12_07_a_command_the_integration_reports_starting_asks_the_watch_to_look() {
    use kr_protocol::root::{CwdRevision, PromptGeneration, RootCommandBlockParams};
    use kr_worker::fence::{CommandHook, Effects, Step};

    let setup = Setup::new();
    let typing = Typing::start(&setup.host, kr_worker::testing::posix_script("exec cat"));
    let hook = |hook: CommandHook| {
        let _ = typing.runtime.session().apply_fence_effects(Effects {
            steps: vec![Step::CommandHook(
                kr_protocol::ids::RequestId::new(1),
                Box::new(hook),
            )],
            ..Effects::default()
        });
    };
    let block = |line, exit_status: Option<u64>| RootCommandBlockParams {
        session_id: session(),
        prompt_generation: PromptGeneration::new(line),
        command: "claude".to_owned(),
        started_at_ms: TimestampMs::new(1),
        duration_ms: Nullable(exit_status.map(|_| kr_protocol::scalars::DurationMs::new(1))),
        exit_status: Nullable(exit_status.map(U64::new)),
        cwd: "/".to_owned(),
        cwd_revision: CwdRevision::new(0),
    };

    // The marks themselves, read before any watch runs to take them: the root program neither
    // reads nor writes, so nothing else marks this session meanwhile.
    let activity = typing.runtime.session().activity();
    let _ = activity.take_foreground();
    hook(CommandHook::Resolve(
        kr_protocol::root::RootCommandResolveParams {
            session_id: session(),
            prompt_generation: PromptGeneration::new(1),
            argv: vec!["claude".to_owned()],
            executable: "/usr/local/bin/claude".to_owned(),
            interactive: true,
            cwd: "/".to_owned(),
            cwd_revision: CwdRevision::new(0),
        },
    ));
    assert!(activity.take_foreground(), "the invocation asked about");
    hook(CommandHook::Block(Box::new(block(1, None))));
    assert!(activity.take_foreground(), "a command starting");
    hook(CommandHook::Block(Box::new(block(1, Some(0)))));
    assert!(
        !activity.take_foreground(),
        "a command's end asks for nothing"
    );

    // And the watch they wake.
    let adoptions = Arc::new(setup.adoptions);
    let watching = tokio::spawn(kr_worker::broker::adoption::watch(
        Arc::clone(&adoptions),
        Arc::downgrade(&typing.runtime),
    ));
    tokio::time::sleep(QUIET_AFTER).await;
    typing.quiet("a session nothing has happened in").await;
    let before = typing.reads();
    hook(CommandHook::Block(Box::new(block(2, None))));
    assert!(
        within(Duration::from_secs(1), || typing.reads() > before).await,
        "a command starting asks the watch to look"
    );
    tokio::time::sleep(QUIET_AFTER).await;
    typing.quiet("the session after that command").await;

    let _ = adoptions.close();
    tokio::time::timeout(LIVENESS, watching)
        .await
        .expect("the watch ends with the session's adoptions")
        .expect("joined");
    typing.close().await;
}

/// KR-REQ-12.07: a program that executes another between the reading of its image and the reading
/// of its arguments is not adopted from that pair. Nothing is adopted on that look, and the next
/// look adopts the program it finds, by its own image and its own arguments.
#[test]
fn kr_req_12_07_an_exec_between_the_image_and_the_arguments_is_refused() {
    let setup = Setup::new();
    let other = setup.another_program("other");
    let go = setup.host.root().join("go");
    let started = setup.start_hopping(&[Hop::new(&go, &other, "stand-in", "hop-b")], false);
    let foreground = Setup::foreground(&started, Vec::new());

    let told = setup.look_with_stops(
        &foreground,
        vec![at(setup.adoptions.pause_before_arguments(), || {
            setup.hop_to_the_stand_in(&go);
        })],
    );
    assert!(
        told.is_empty(),
        "a program that changed between its image and its arguments is not adopted: {told:?}"
    );

    let told = setup.adopt(&foreground);
    assert_eq!(told.len(), 1, "the next look adopts it: {told:?}");
    let instance = told[0].application_instance_id;
    let profile = setup.broker.profile_of(instance).expect("its profile");
    assert_eq!(
        profile.binary.resolved_path,
        canonical(&other),
        "it is adopted by the image it runs"
    );
    assert_eq!(
        profile.arguments.get(1..),
        Some(&hop_arguments("the_stand_in_program", "hop-b")[..]),
        "and by the arguments it runs with"
    );
    assert_eq!(
        setup.bound_to(instance),
        Some(setup.packages[0].package_digest)
    );
    started.end();
}

/// KR-REQ-12.07: the same when the program executes another path to the same file: its image is
/// the same file and the same digest, and only the path it is read as differs. Linux names the path
/// the program was executed by; macOS names the file's own, so there a link reads as the same image.
#[cfg(target_os = "linux")]
#[test]
fn kr_req_12_07_an_exec_to_another_path_of_the_same_file_is_refused() {
    let setup = Setup::new();
    let directory = setup.host.root().join("link");
    std::fs::create_dir_all(&directory).expect("a folder for the link");
    let link = directory.join(fixture::COMMAND);
    std::fs::hard_link(&setup.program, &link).expect("a second path to the program's file");
    let go = setup.host.root().join("go");
    let started = setup.start_hopping(&[Hop::new(&go, &link, "stand-in", "hop-b")], false);
    let foreground = Setup::foreground(&started, Vec::new());

    let told = setup.look_with_stops(
        &foreground,
        vec![at(setup.adoptions.pause_before_arguments(), || {
            setup.hop_to_the_stand_in(&go);
        })],
    );
    assert!(
        told.is_empty(),
        "a program executed by another path is not adopted by the path it was read as: {told:?}"
    );

    let told = setup.adopt(&foreground);
    assert_eq!(told.len(), 1, "the next look adopts it: {told:?}");
    let profile = setup
        .broker
        .profile_of(told[0].application_instance_id)
        .expect("its profile");
    assert_eq!(profile.binary.resolved_path, canonical(&link));
    assert_eq!(
        profile.arguments.get(1..),
        Some(&hop_arguments("the_stand_in_program", "hop-b")[..])
    );
    started.end();
}

/// KR-REQ-12.07, the stated limit: a program that executes another and then executes its own image
/// again between the reads is adopted as the image it is and the arguments it had in between. The
/// look reads no count of executions, so nothing tells the chain from one program. The case pins
/// what is recorded; a change that refuses the chain turns it red, and it is then rewritten.
#[test]
fn kr_req_12_07_an_exec_chain_back_to_the_same_image_is_the_stated_limit() {
    let setup = Setup::new();
    let other = setup.another_program("other");
    let (first, second) = (
        setup.host.root().join("go-1"),
        setup.host.root().join("go-2"),
    );
    let started = setup.start_hopping(
        &[
            Hop::new(&first, &other, "helper", "hop-b"),
            Hop::new(&second, &setup.program, "stand-in", "hop-a2"),
        ],
        false,
    );
    let foreground = Setup::foreground(&started, Vec::new());

    let told = setup.look_with_stops(
        &foreground,
        vec![
            at(setup.adoptions.pause_before_arguments(), || {
                std::fs::write(&first, b"").expect("lets the helper execute");
                until("the second program runs", || {
                    setup.marks().join("hop-b").exists()
                });
            }),
            at(setup.adoptions.pause_after_arguments(), || {
                setup.hop_to_the_stand_in(&second);
            }),
        ],
    );
    assert_eq!(told.len(), 1, "the chain is adopted: {told:?}");
    let instance = told[0].application_instance_id;
    let profile = setup.broker.profile_of(instance).expect("its profile");
    assert_eq!(
        profile.binary.resolved_path,
        canonical(&setup.program),
        "the image it runs at the end"
    );
    assert_eq!(
        profile.arguments.get(1..),
        Some(&hop_arguments("the_exec_helper_program", "hop-b")[..]),
        "and the arguments the program in between had"
    );
    assert_eq!(
        told[0].refusal.as_ref().map(String::as_str),
        Some(ADOPTED_REFUSAL),
        "a program adopted that way is refused its bridges"
    );
    assert!(
        !setup.broker.holds_process(&started.process),
        "and has no process record"
    );
    assert_eq!(
        setup.bound_to(instance),
        Some(setup.packages[0].package_digest)
    );
    started.end();
}

/// KR-REQ-12.07: what is recorded is what the look read inside its bracket. A program that
/// executes another once everything has been read, or whose file is replaced then, is recorded as
/// the image, the digest and the arguments the look read.
#[test]
fn kr_req_12_07_an_exec_or_a_replacement_after_the_last_read_changes_nothing_recorded() {
    // The program executes the system's `sleep` after the last read.
    let setup = Setup::new();
    let image = canonical(&setup.program);
    let original = digest_of(&setup.program);
    let go = setup.host.root().join("go");
    let started = setup.start_hopping(
        &[Hop::new(&go, Path::new("/bin/sleep"), "sleep", "hop-s")],
        false,
    );
    let pid = started.child.id();
    let foreground = Setup::foreground(&started, Vec::new());
    let told = setup.look_with_stops(
        &foreground,
        vec![at(setup.adoptions.pause_after_bracket(), || {
            std::fs::write(&go, b"").expect("lets the helper execute");
            until("the program has taken over", || taken_over(pid, &image));
        })],
    );
    assert_eq!(told.len(), 1, "the program is adopted: {told:?}");
    let profile = setup
        .broker
        .profile_of(told[0].application_instance_id)
        .expect("its profile");
    assert_eq!(
        profile.binary.resolved_path, image,
        "as the image it was read as"
    );
    assert_eq!(
        profile.binary.digest, original,
        "with the digest of the image that was read, not of the program that took its place"
    );
    assert_eq!(
        profile.arguments.get(1..),
        Some(&hop_arguments("the_exec_helper_program", "hop-a")[..]),
        "and the arguments that were read"
    );
    started.end();

    // The program's file is replaced after the last read.
    let setup = Setup::new();
    let original = digest_of(&setup.program);
    let started = setup.start();
    let foreground = Setup::foreground(&started, Vec::new());
    let told = setup.look_with_stops(
        &foreground,
        vec![at(setup.adoptions.pause_after_bracket(), || {
            replace_with_other_bytes(&setup.program);
        })],
    );
    assert_eq!(told.len(), 1, "the program is adopted: {told:?}");
    let profile = setup
        .broker
        .profile_of(told[0].application_instance_id)
        .expect("its profile");
    assert_eq!(
        profile.binary.digest, original,
        "the digest is of the file the look opened, not of the file the path names now"
    );
    started.end();
}

/// KR-REQ-12.07: a program whose file is replaced while the look is reading it is not adopted on
/// that look. Linux reports the replaced image's path with a suffix that says it is deleted, which
/// no package recognises, so the program stays unrecognised as it does when its file was replaced
/// before the look. macOS names the path, so the next look adopts the program by what the path names
/// then, which is a stated limit. A program that is replaced and executes the replacement is refused
/// by the file it runs, as its path is the same.
#[test]
fn kr_req_12_07_a_replacement_inside_the_bracket_is_refused() {
    let setup = Setup::new();
    let started = setup.start();
    let foreground = Setup::foreground(&started, Vec::new());
    let told = setup.look_with_stops(
        &foreground,
        vec![at(setup.adoptions.pause_before_arguments(), || {
            replace_with_other_bytes(&setup.program);
        })],
    );
    assert!(
        told.is_empty(),
        "a program whose file was replaced meanwhile is not adopted: {told:?}"
    );
    #[cfg(target_os = "linux")]
    {
        assert!(
            setup.adoptions.look(&foreground).is_empty(),
            "the program a replaced path no longer names stays unrecognised"
        );
        assert_eq!(setup.adoptions.adopted(&started.process), None);
    }
    #[cfg(target_os = "macos")]
    {
        let replacement = digest_of(&setup.program);
        let told = setup.adopt(&foreground);
        assert_eq!(told.len(), 1, "the next look adopts it: {told:?}");
        let profile = setup
            .broker
            .profile_of(told[0].application_instance_id)
            .expect("its profile");
        assert_eq!(
            profile.binary.digest, replacement,
            "by the file its path names then"
        );
    }
    started.end();

    // The path is replaced and the program executes the replacement: the path is the same and the
    // file is not.
    let setup = Setup::new();
    let go = setup.host.root().join("go");
    let started = setup.start_hopping(
        &[Hop::new(&go, &setup.program, "stand-in", "hop-a2")],
        false,
    );
    let foreground = Setup::foreground(&started, Vec::new());
    let told = setup.look_with_stops(
        &foreground,
        vec![at(setup.adoptions.pause_before_arguments(), || {
            kr_ipc::testing::place_program(
                &std::env::current_exe().expect("this test's own binary"),
                &setup.program,
            );
            setup.hop_to_the_stand_in(&go);
        })],
    );
    assert!(
        told.is_empty(),
        "a program that runs another file at the same path is not adopted: {told:?}"
    );
    let told = setup.adopt(&foreground);
    assert_eq!(told.len(), 1, "the next look adopts it: {told:?}");
    let profile = setup
        .broker
        .profile_of(told[0].application_instance_id)
        .expect("its profile");
    assert_eq!(profile.binary.resolved_path, canonical(&setup.program));
    assert_eq!(
        profile.arguments.get(1..),
        Some(&hop_arguments("the_stand_in_program", "hop-a2")[..])
    );
    started.end();
}

/// KR-REQ-12.07: a program that no longer runs the file that was hashed is not adopted, though that
/// file was neither written nor renamed. The folder that holds the file is moved aside and another
/// folder, which holds another file, takes its name; the program then executes the path it was
/// started by, which now names the other file, with the same process identifier. The first file
/// keeps its device, file number, size and times, so only the comparison of the file the program
/// runs with the file that was hashed can see the exec.
#[test]
fn kr_req_12_07_an_exec_of_another_file_at_the_same_path_with_the_first_file_untouched_is_refused()
{
    use std::os::unix::fs::MetadataExt as _;

    // What the whole-identity comparison reads of a file.
    let identity = |file: &std::fs::Metadata| {
        (
            file.dev(),
            file.ino(),
            file.len(),
            (file.mtime(), file.mtime_nsec()),
            (file.ctime(), file.ctime_nsec()),
        )
    };
    let setup = Setup::new();
    let name = setup.program.file_name().expect("a file name").to_owned();
    let folder = setup.program.parent().expect("a folder").to_owned();
    let moved = setup.host.root().join("moved-aside");
    let other = setup.host.root().join("other");
    std::fs::create_dir_all(&other).expect("a folder for the other file");
    kr_ipc::testing::place_program(
        &std::env::current_exe().expect("this test's own binary"),
        &other.join(&name),
    );
    let first = identity(&std::fs::metadata(&setup.program).expect("the first file"));
    let go = setup.host.root().join("go");
    let started = setup.start_hopping(
        &[Hop::new(&go, &setup.program, "stand-in", "hop-b1")],
        false,
    );
    let foreground = Setup::foreground(&started, Vec::new());
    let told = setup.look_with_stops(
        &foreground,
        vec![at(setup.adoptions.pause_before_arguments(), || {
            std::fs::rename(&folder, &moved).expect("the folder of the first file moves aside");
            std::fs::rename(&other, &folder).expect("the other folder takes its name");
            setup.hop_to_the_stand_in(&go);
        })],
    );
    assert!(
        told.is_empty(),
        "a program that runs another file than the one hashed is not adopted: {told:?}"
    );
    assert_eq!(
        identity(&std::fs::metadata(moved.join(&name)).expect("the first file, moved aside")),
        first,
        "the first file was neither written nor renamed"
    );
    let told = setup.adopt(&foreground);
    assert_eq!(told.len(), 1, "the next look adopts it: {told:?}");
    let profile = setup
        .broker
        .profile_of(told[0].application_instance_id)
        .expect("its profile");
    assert_eq!(profile.binary.resolved_path, canonical(&setup.program));
    started.end();
}

/// KR-REQ-12.07, the stated limit: an exec from a thread other than the program's main one keeps
/// the process's identifier and start identity, so it is the same case as any exec: the look that
/// read the image before it and the arguments after it adopts nothing, and the next look adopts the
/// program that runs.
#[test]
fn kr_req_12_07_an_exec_from_another_thread_is_one_exec() {
    let setup = Setup::new();
    let other = setup.another_program("other");
    let go = setup.host.root().join("go");
    let started = setup.start_hopping(&[Hop::new(&go, &other, "stand-in", "hop-b")], true);
    let foreground = Setup::foreground(&started, Vec::new());

    let told = setup.look_with_stops(
        &foreground,
        vec![at(setup.adoptions.pause_before_arguments(), || {
            setup.hop_to_the_stand_in(&go);
        })],
    );
    assert!(
        told.is_empty(),
        "a program that changed between its image and its arguments is not adopted: {told:?}"
    );
    assert!(
        kr_ipc::identity::process_start_identity(started.child.id())
            .is_ok_and(|now| now.matches(&started.process)),
        "the thread's exec keeps the process's identity"
    );

    let told = setup.adopt(&foreground);
    assert_eq!(told.len(), 1, "the next look adopts it: {told:?}");
    assert_eq!(
        setup.adoptions.adopted(&started.process),
        Some(told[0].application_instance_id),
        "under the identity it had before"
    );
    let profile = setup
        .broker
        .profile_of(told[0].application_instance_id)
        .expect("its profile");
    assert_eq!(profile.binary.resolved_path, canonical(&other));
    assert_eq!(
        profile.arguments.get(1..),
        Some(&hop_arguments("the_stand_in_program", "hop-b")[..])
    );
    started.end();
}

/// Real `KERN_PROCARGS2` records of `yes` children on macOS 27.2.1, read as the kernel returned
/// them: the argument count, the path the program was executed by, as many zero bytes as pad that
/// path to a multiple of eight (one to eight, an empty first argument adding one), the arguments,
/// and the environment where the kernel returned it.
mod procargs2 {
    pub const PLAIN: &[u8] =
        b"\x03\x00\x00\x00/usr/bin/yes\x00\x00\x00\x00yes\x00/opt/agent/cli.js\x00x\x00";
    pub const EMPTY_ARGV0: &[u8] =
        b"\x03\x00\x00\x00/usr/bin/yes\x00\x00\x00\x00\x00/opt/agent/cli.js\x00x\x00E=e\x00";
    pub const EMPTY_ARGV1: &[u8] =
        b"\x03\x00\x00\x00/usr/bin/yes\x00\x00\x00\x00yes\x00\x00/opt/agent/cli.js\x00";
    pub const EMPTY_AFTER: &[u8] =
        b"\x04\x00\x00\x00/usr/bin/yes\x00\x00\x00\x00yes\x00/opt/agent/cli.js\x00\x00x\x00";
    pub const TWO_EMPTY: &[u8] =
        b"\x04\x00\x00\x00/usr/bin/yes\x00\x00\x00\x00yes\x00\x00\x00/opt/agent/cli.js\x00";
    pub const ONE_ARGUMENT: &[u8] = b"\x01\x00\x00\x00/usr/bin/yes\x00\x00\x00\x00yes\x00";
    pub const INVALID_UTF8: &[u8] =
        b"\x02\x00\x00\x00/usr/bin/yes\x00\x00\x00\x00yes\x00/opt/agent/\xff\xfe.js\x00";
    pub const PADDED_BY_EIGHT: &[u8] =
        b"\x02\x00\x00\x00/usr/bin/././yes\x00\x00\x00\x00\x00\x00\x00\x00yes\x00/opt/agent/cli.js\x00";
    pub const PADDED_BY_ONE: &[u8] =
        b"\x02\x00\x00\x00/usr/bin//./yes\x00yes\x00/opt/agent/cli.js\x00";
}

/// KR-REQ-12.07: the macOS argument record is read by position. The second argument is the exact
/// bytes the kernel holds when the record proves its position, and none where an empty first or
/// second argument or an argument that is not an absolute path leaves it in doubt. A record in
/// which a check fails is read as nothing, never as a vector. The vector is exact wherever the
/// record is read as the observed layout.
#[test]
fn kr_req_12_07_the_macos_argument_record_is_read_by_position() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt as _;

    let strings = |vector: &[&str]| {
        vector
            .iter()
            .map(|text| (*text).to_owned())
            .collect::<Vec<_>>()
    };
    let script = |path: &str| Some(OsString::from(path));

    let read = parse_kern_procargs2(procargs2::PLAIN).expect("a plain record");
    assert_eq!(read.vector, strings(&["yes", "/opt/agent/cli.js", "x"]));
    assert_eq!(read.script_argument, script("/opt/agent/cli.js"));

    let read = parse_kern_procargs2(procargs2::EMPTY_ARGV0).expect("an empty first argument");
    assert_eq!(read.vector, strings(&["", "/opt/agent/cli.js", "x"]));
    assert_eq!(
        read.script_argument, None,
        "an empty first argument leaves the position in doubt"
    );

    let read = parse_kern_procargs2(procargs2::EMPTY_ARGV1).expect("an empty second argument");
    assert_eq!(read.vector, strings(&["yes", "", "/opt/agent/cli.js"]));
    assert_eq!(
        read.script_argument, None,
        "an empty second argument is no script, and the third is not the second"
    );

    let read =
        parse_kern_procargs2(procargs2::EMPTY_AFTER).expect("an empty argument after the second");
    assert_eq!(read.vector, strings(&["yes", "/opt/agent/cli.js", "", "x"]));
    assert_eq!(
        read.script_argument,
        script("/opt/agent/cli.js"),
        "the arguments are read one after another"
    );

    let read = parse_kern_procargs2(procargs2::TWO_EMPTY).expect("two empty arguments");
    assert_eq!(read.vector, strings(&["yes", "", "", "/opt/agent/cli.js"]));
    assert_eq!(read.script_argument, None);

    let read = parse_kern_procargs2(procargs2::ONE_ARGUMENT).expect("one argument");
    assert_eq!(read.vector, strings(&["yes"]));
    assert_eq!(read.script_argument, None, "one argument has no second");

    let read = parse_kern_procargs2(procargs2::INVALID_UTF8).expect("an argument that is not text");
    assert_eq!(
        read.vector,
        strings(&["yes", "/opt/agent/\u{fffd}\u{fffd}.js"]),
        "the vector is text"
    );
    assert_eq!(
        read.script_argument,
        Some(OsString::from_vec(b"/opt/agent/\xff\xfe.js".to_vec())),
        "and the second argument is the exact bytes"
    );

    for (which, record) in [
        ("eight zero bytes", procargs2::PADDED_BY_EIGHT),
        ("one zero byte", procargs2::PADDED_BY_ONE),
    ] {
        let read = parse_kern_procargs2(record).expect("a padded record");
        assert_eq!(
            read.vector,
            strings(&["yes", "/opt/agent/cli.js"]),
            "{which}"
        );
        assert_eq!(
            read.script_argument,
            script("/opt/agent/cli.js"),
            "padded by {which}"
        );
    }

    // A record the kernel is not seen to lay out as observed is read as nothing: the reading does
    // not say what the arguments are, so nothing is adopted from it. Each record below was read as
    // arguments by a reading that fell back to the non-empty strings after the path.
    let doubtful: [(&str, &[u8]); 5] = [
        (
            // The padding is one zero byte where this path needs four, and an environment string
            // follows the arguments.
            "a path padded by less than the layout observed, an environment string behind",
            b"\x02\x00\x00\x00/usr/bin/yes\x00yes\x00\x00TOKEN=secret\x00",
        ),
        (
            "fewer arguments than the count",
            b"\x05\x00\x00\x00/usr/bin/yes\x00\x00\x00\x00yes\x00/opt/agent/cli.js\x00x\x00",
        ),
        (
            "a last argument with no end",
            b"\x02\x00\x00\x00/usr/bin/yes\x00\x00\x00\x00yes\x00/opt/agent/cli.js",
        ),
        (
            // Seven zero bytes where four pad the path leave three empty arguments, which are more
            // than the two the kernel counts.
            "more leading empty arguments than the count",
            b"\x02\x00\x00\x00/usr/bin/yes\x00\x00\x00\x00\x00\x00\x00yes\x00",
        ),
        ("no end of the path", b"\x02\x00\x00\x00/usr/bin/yes"),
    ];
    let read_as_arguments: Vec<&str> = doubtful
        .iter()
        .filter(|(_, record)| parse_kern_procargs2(record).is_some())
        .map(|(which, _)| *which)
        .collect();
    assert!(
        read_as_arguments.is_empty(),
        "records read as arguments that are read as nothing: {read_as_arguments:?}"
    );
    // A record with a very long run of zero bytes after the path is refused before any argument is
    // made of it.
    let mut run = b"\x01\x00\x00\x00/usr/bin/yes".to_vec();
    run.resize(run.len() + (1 << 20), 0);
    assert!(
        parse_kern_procargs2(&run).is_none(),
        "a run of a million zero bytes is more empty arguments than any count"
    );
    // The stated limit of a rewritten area: the record names no end of the arguments, so a process
    // that overwrote its argument terminators has the strings that follow, its environment, read as
    // the arguments the kernel still counts.
    let merged =
        b"\x04\x00\x00\x00/usr/bin/yes\x00\x00\x00\x00yes\x00/opt/agent/cli.js\x00x\x00E=e\x00"
            .as_slice();
    assert_eq!(
        parse_kern_procargs2(merged)
            .expect("a record that counts more arguments than it holds before the environment")
            .vector,
        strings(&["yes", "/opt/agent/cli.js", "x", "E=e"]),
        "a rewritten area can put an environment string into the vector"
    );
    let relative =
        b"\x02\x00\x00\x00/usr/bin/yes\x00\x00\x00\x00yes\x00opt/agent/cli.js\x00".as_slice();
    assert_eq!(
        parse_kern_procargs2(relative)
            .expect("a relative path")
            .script_argument,
        None,
        "a relative path"
    );
    let option = b"\x02\x00\x00\x00/usr/bin/yes\x00\x00\x00\x00yes\x00-\x00".as_slice();
    assert_eq!(
        parse_kern_procargs2(option)
            .expect("an option")
            .script_argument,
        None,
        "an option"
    );
    assert!(
        parse_kern_procargs2(b"\x02\x00").is_none(),
        "no room for the count"
    );
    assert!(
        parse_kern_procargs2(b"\x00\x00\x00\x00/usr/bin/yes\x00\x00\x00\x00").is_none(),
        "no arguments at all"
    );
}

/// The most that the operands of a `yes` program may total in [`start_yes`], each counted with the
/// zero byte that ends it.
///
/// Given more than half of the C library's buffer size (512 bytes with musl, 4096 with glibc), GNU
/// `yes` writes its output over its own operand strings: the zero byte after each becomes a space
/// and the last one a line feed. The program has then rewritten its argument area, and the kernel
/// gives an area whose last byte is not zero as the one string at its start, at most a page of it.
/// A reading of such a program is not a reading of the area it was started with, and which one the
/// reader gets depends on how soon after the start it reads.
const YES_OPERANDS_LEFT_ALONE: usize = 512;

/// Starts `/usr/bin/yes` with exactly `arguments` as its vector, its output held by a pipe nobody
/// reads, so that it runs until it is ended whatever it is given. A long area is made by the first
/// argument, which `yes` leaves alone; the operands that follow stay within
/// [`YES_OPERANDS_LEFT_ALONE`].
///
/// # Panics
///
/// Panics when the operands are longer than that, or the program does not start.
fn start_yes(arguments: &[&[u8]]) -> Child {
    use std::os::unix::ffi::OsStrExt as _;

    let operands: usize = arguments[1..]
        .iter()
        .map(|argument| argument.len() + 1)
        .sum();
    assert!(
        operands <= YES_OPERANDS_LEFT_ALONE,
        "operands of {operands} bytes may be rewritten in place by the program that holds them"
    );
    let mut command = Command::new("/usr/bin/yes");
    command.arg0(std::ffi::OsStr::from_bytes(arguments[0]));
    for argument in &arguments[1..] {
        command.arg(std::ffi::OsStr::from_bytes(argument));
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let child = command.spawn().expect("yes starts");
    #[cfg(target_os = "linux")]
    let child = started_for_good(child);
    child
}

/// KR-REQ-12.07: the reader gives the second argument of a real process exactly, on each platform,
/// and gives none where it cannot know the position or the argument is not an absolute path. The
/// vector it gives is exact too.
#[test]
fn kr_req_12_07_the_reader_gives_the_second_argument_of_a_real_process_exactly() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt as _;

    let read_of = |arguments: &[&[u8]]| {
        let mut child = start_yes(arguments);
        let read = arguments_of(child.id()).expect("the arguments of a running process");
        let _ = child.kill();
        let _ = child.wait();
        read
    };
    let lossy = |argument: &[u8]| String::from_utf8_lossy(argument).into_owned();

    // Spaces and characters outside ASCII are in the path and nothing shifts.
    let path = "/opt/agent/my cli \u{fc}.js".as_bytes();
    let read = read_of(&[b"yes", path, b"y"]);
    assert_eq!(read.vector, [lossy(b"yes"), lossy(path), lossy(b"y")]);
    assert_eq!(
        read.script_argument,
        Some(OsString::from_vec(path.to_vec()))
    );

    // An empty first argument: Linux counts every argument, macOS leaves the position in doubt.
    let read = read_of(&[b"", b"/opt/agent/cli.js", b"y"]);
    assert_eq!(
        read.vector,
        ["", "/opt/agent/cli.js", "y"],
        "nothing is dropped or moved"
    );
    assert_eq!(
        read.script_argument,
        cfg!(target_os = "linux").then(|| OsString::from("/opt/agent/cli.js")),
        "the second argument, where the platform's reading proves it"
    );

    // An empty second argument is no script, and the third argument is not the second.
    let read = read_of(&[b"yes", b"", b"/opt/agent/cli.js"]);
    assert_eq!(read.vector, ["yes", "", "/opt/agent/cli.js"]);
    assert_eq!(read.script_argument, None);

    // An empty argument after the second leaves the second as it is.
    let read = read_of(&[b"yes", b"/opt/agent/cli.js", b"", b"y"]);
    assert_eq!(read.vector, ["yes", "/opt/agent/cli.js", "", "y"]);
    assert_eq!(
        read.script_argument,
        Some(OsString::from("/opt/agent/cli.js"))
    );

    // A pathname that is not text is the exact bytes, never a copy with replacement characters.
    let path = b"/opt/agent/\xff\xfe.js".as_slice();
    let read = read_of(&[b"yes", path]);
    assert_eq!(read.vector, [lossy(b"yes"), lossy(path)]);
    assert_eq!(
        read.script_argument,
        Some(OsString::from_vec(path.to_vec()))
    );

    // One argument has no second, and a second that is not an absolute path is no script.
    assert_eq!(read_of(&[b"yes"]).script_argument, None, "one argument");
    assert_eq!(
        read_of(&[b"yes", b"opt/agent/cli.js"]).script_argument,
        None,
        "a relative path"
    );
    assert_eq!(
        read_of(&[b"yes", b"-"]).script_argument,
        None,
        "an option's start"
    );
}

/// KR-REQ-12.07: a program that rewrites its own argument area, as one that sets its process title
/// does, claims nothing: whatever the area held before, the reader gives no second argument. (An
/// area rewritten into another valid vector is read as the vector it now is, which is the stated
/// limit of a rewritten area.)
#[test]
fn kr_req_12_07_a_program_that_rewrote_its_argument_area_claims_nothing() {
    let setup = Setup::new();
    let mut command = Command::new(&setup.program);
    command
        .args(hop_arguments("the_retitling_program", "hop-a"))
        .env(STAND_IN, "60")
        .env(STAND_IN_RUNNING, setup.running())
        .current_dir(setup.host.root());
    let started = setup.spawn_in_a_group(command);
    until("the program has rewritten its arguments", || {
        setup.running().exists()
    });

    let read = arguments_of(started.child.id()).expect("the arguments of a running process");
    assert_eq!(
        read.vector.first().map(String::as_str),
        Some("retitled"),
        "the area holds what the program wrote"
    );
    assert_eq!(read.script_argument, None, "and claims no script");
    started.end();
}

/// KR-REQ-12.07: the Linux command line is read by position, from the bytes one read call gave: the
/// arguments are what lies between the zero bytes, empty ones included, the second argument is the
/// exact bytes when the reading ends where the kernel ends an area, and an empty reading names
/// nothing.
#[test]
fn kr_req_12_07_the_linux_command_line_is_read_by_position() {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt as _;

    let strings = |vector: &[&str]| {
        vector
            .iter()
            .map(|text| (*text).to_owned())
            .collect::<Vec<_>>()
    };
    let script = |path: &str| Some(OsString::from(path));

    assert!(
        parse_cmdline(b"").is_none(),
        "an empty reading, as a process that ended or is being started gives, is read as nothing"
    );
    assert!(
        parse_cmdline(b"\0").is_none(),
        "so is a reading of one empty argument"
    );

    let read = parse_cmdline(b"yes\0/opt/agent/cli.js\0x\0").expect("a plain reading");
    assert_eq!(read.vector, strings(&["yes", "/opt/agent/cli.js", "x"]));
    assert_eq!(read.script_argument, script("/opt/agent/cli.js"));

    assert!(
        parse_cmdline(b"yes\0/opt/agent/cli.js\0x").is_none(),
        "a reading with a zero byte inside and none at its end is cut or rewritten, and is refused"
    );
    assert!(
        parse_cmdline(b"\0x").is_none(),
        "and a zero byte at the start is one inside"
    );

    let read = parse_cmdline(b"retitled\0").expect("a title with its zero");
    assert_eq!(read.vector, strings(&["retitled"]));
    assert_eq!(read.script_argument, None, "a title has no second argument");
    let read = parse_cmdline(b"retitled").expect("a title of a page, with no zero");
    assert_eq!(read.vector, strings(&["retitled"]));
    assert_eq!(read.script_argument, None);

    let read = parse_cmdline(b"\0/opt/agent/cli.js\0y\0").expect("an empty first argument");
    assert_eq!(read.vector, strings(&["", "/opt/agent/cli.js", "y"]));
    assert_eq!(
        read.script_argument,
        script("/opt/agent/cli.js"),
        "every position is exact"
    );

    let read = parse_cmdline(b"yes\0\0/opt/agent/cli.js\0").expect("an empty second argument");
    assert_eq!(read.vector, strings(&["yes", "", "/opt/agent/cli.js"]));
    assert_eq!(read.script_argument, None, "an empty second argument");

    let read = parse_cmdline(b"yes\0/opt/agent/cli.js\0\0y\0").expect("an empty argument after");
    assert_eq!(read.vector, strings(&["yes", "/opt/agent/cli.js", "", "y"]));
    assert_eq!(read.script_argument, script("/opt/agent/cli.js"));

    let read = parse_cmdline(b"yes\0/opt/agent/\xff\xfe.js\0").expect("an argument not text");
    assert_eq!(
        read.vector,
        strings(&["yes", "/opt/agent/\u{fffd}\u{fffd}.js"])
    );
    assert_eq!(
        read.script_argument,
        Some(OsString::from_vec(b"/opt/agent/\xff\xfe.js".to_vec())),
        "the exact bytes"
    );

    assert_eq!(
        parse_cmdline(b"yes\0opt/agent/cli.js\0")
            .expect("a relative path")
            .script_argument,
        None
    );
    assert_eq!(
        parse_cmdline(b"yes\0-\0")
            .expect("an option")
            .script_argument,
        None
    );
    assert_eq!(
        parse_cmdline(b"yes\0")
            .expect("one argument")
            .script_argument,
        None
    );
}

/// A reader that answers like a file the kernel reads: each call fills the buffer from where the
/// last ended, with at most `answer` bytes where it is set. It counts the calls made on it.
struct Answering<'a> {
    area: &'a [u8],
    answer: Option<usize>,
    calls: &'a std::cell::Cell<usize>,
}

impl std::io::Read for Answering<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        self.calls.set(self.calls.get() + 1);
        let length = buffer
            .len()
            .min(self.area.len())
            .min(self.answer.unwrap_or(usize::MAX));
        buffer[..length].copy_from_slice(&self.area[..length]);
        self.area = &self.area[length..];
        Ok(length)
    }
}

/// KR-REQ-12.07: one reading of the Linux command line is one read call. A call that fills its
/// buffer is made again whole from the start into the largest buffer, never continued, and a
/// reading that fills the largest buffer, which no program started in the usual way can, is read as
/// nothing.
#[test]
fn kr_req_12_07_a_reading_that_fills_its_buffer_is_made_again_whole_or_refused() {
    use std::cell::Cell;

    // A command line of `length` bytes: arguments of `a`, the second an absolute path.
    let area = |length: usize| {
        let mut bytes = b"yes\0/".to_vec();
        bytes.resize(length - 1, b'a');
        bytes.push(0);
        bytes
    };
    let read = |area: &[u8], answer: Option<usize>| {
        let (opens, calls) = (Cell::new(0), Cell::new(0));
        let arguments = arguments_from(|| {
            opens.set(opens.get() + 1);
            Some(Answering {
                area,
                answer,
                calls: &calls,
            })
        });
        (arguments, opens.get(), calls.get())
    };

    // An area below the first buffer: one open, one call.
    let small = area(1000);
    let (arguments, opens, calls) = read(&small, None);
    assert_eq!(
        arguments.expect("a small area").vector[1].len(),
        1000 - "yes\0".len() - 1,
        "every byte of the second argument"
    );
    assert_eq!((opens, calls), (1, 1), "one reading, one call");

    // An area that fills the first buffer, exactly and by more: the first call cannot tell whether
    // it is whole, so a second reading is made from the start, into the largest buffer, in one call.
    for length in [FIRST_READING, FIRST_READING + 1, 300_000] {
        let large = area(length);
        let (arguments, opens, calls) = read(&large, None);
        let arguments = arguments.expect("an area above the first buffer");
        assert_eq!(
            arguments.vector.concat().len(),
            length - 2,
            "every argument is read, not the first buffer's worth"
        );
        assert_eq!(
            (opens, calls),
            (2, 2),
            "two readings, one call each: {length}"
        );
    }

    // A call that answers fewer bytes than the area holds is what the call gave: nothing is read
    // from where it ended, and a cut inside a string is refused (its own case holds that rule).
    let (arguments, opens, calls) = read(&area(1000), Some(10));
    assert!(
        arguments.is_none(),
        "the ten bytes it gave end inside a string"
    );
    assert_eq!((opens, calls), (1, 1), "the area is not continued");

    // An area that fills the largest buffer is refused, after its two readings.
    let (arguments, opens, calls) = read(&area(LARGEST_AREA + 1), None);
    assert!(
        arguments.is_none(),
        "a reading that fills the largest buffer"
    );
    assert_eq!((opens, calls), (2, 2));
    let (arguments, ..) = read(&area(LARGEST_AREA - 1), None);
    assert!(
        arguments.is_some(),
        "an area one byte below the largest buffer fits"
    );

    // A file that cannot be opened or read answers nothing.
    assert!(arguments_from::<&[u8]>(|| None).is_none());
}

/// KR-REQ-12.07: a Linux reading that holds a zero byte inside and none at its end is cut or
/// rewritten, and the look adopts nothing from it. Fed through the reader that answers fewer bytes
/// than the area holds, as the kernel does where a page of the area could not be read. A reading cut
/// directly after a zero byte cannot be told from a whole area and is read as one (the stated limit),
/// and one cut before any zero byte is the one-string form a retitled process gives.
#[test]
fn kr_req_12_07_a_reading_cut_inside_a_string_is_refused() {
    use std::cell::Cell;
    use std::ffi::OsString;

    // `yes`, `/opt/agent/cli.js` and `x`, each with its zero byte: 24 bytes.
    let area = b"yes\0/opt/agent/cli.js\0x\0";
    let read = |answer: Option<usize>| {
        let (opens, calls) = (Cell::new(0), Cell::new(0));
        let arguments = arguments_from(|| {
            opens.set(opens.get() + 1);
            Some(Answering {
                area,
                answer,
                calls: &calls,
            })
        });
        (arguments, opens.get(), calls.get())
    };

    for cut in [5, 10, 21, 23] {
        let (arguments, opens, calls) = read(Some(cut));
        assert!(
            arguments.is_none(),
            "a reading of {cut} bytes ends inside a string and is refused"
        );
        assert_eq!((opens, calls), (1, 1), "one reading, one call: {cut}");
    }

    let (arguments, opens, calls) = read(Some(22));
    let arguments = arguments.expect("a cut directly after a zero byte reads as a whole area");
    assert_eq!(arguments.vector, ["yes", "/opt/agent/cli.js"]);
    assert_eq!(
        arguments.script_argument,
        Some(OsString::from("/opt/agent/cli.js"))
    );
    assert_eq!((opens, calls), (1, 1));

    let (arguments, ..) = read(Some(3));
    let arguments = arguments.expect("a cut before any zero byte is the one-string form");
    assert_eq!(arguments.vector, ["yes"]);
    assert_eq!(arguments.script_argument, None);

    let (arguments, ..) = read(None);
    assert_eq!(
        arguments.expect("the whole area").vector,
        ["yes", "/opt/agent/cli.js", "x"]
    );
}

/// KR-REQ-12.07: the reader gives every argument of a process whose argument area is larger than a
/// page and than the first buffer it reads into, with the second argument as the exact bytes. The
/// first argument fills the first buffer, so the arguments after it are read by the second call.
#[test]
fn kr_req_12_07_the_reader_gives_every_argument_of_a_process_with_a_large_area() {
    use std::ffi::OsString;

    let lengths = [100_000_usize, 200, 100];
    let arguments: Vec<Vec<u8>> = lengths
        .iter()
        .enumerate()
        .map(|(index, length)| {
            let mut argument = if index == 1 {
                b"/".to_vec()
            } else {
                Vec::new()
            };
            argument.resize(*length, b'a' + u8::try_from(index).expect("a small index"));
            argument
        })
        .collect();
    let area: usize = arguments.iter().map(|argument| argument.len() + 1).sum();
    assert!(
        area > FIRST_READING && arguments[0].len() > FIRST_READING,
        "the area is larger than the first buffer, which is larger than a page, and the first \
         argument fills the buffer: {area}"
    );
    let refs: Vec<&[u8]> = arguments.iter().map(Vec::as_slice).collect();
    let mut child = start_yes(&refs);
    let read = arguments_of(child.id()).expect("the arguments of a running process");
    let _ = child.kill();
    let _ = child.wait();

    assert_eq!(read.vector.len(), 3);
    for (index, argument) in arguments.iter().enumerate() {
        assert_eq!(
            read.vector[index].as_bytes(),
            argument.as_slice(),
            "argument {index} is read whole"
        );
    }
    assert_eq!(
        read.script_argument,
        Some(OsString::from(
            String::from_utf8_lossy(&arguments[1]).into_owned()
        ))
    );
}

/// KR-REQ-12.07: a process that has ended, whose command line the kernel reads as nothing, gives no
/// arguments. (Linux: the process is a zombie until its parent, this test, collects it.)
#[cfg(target_os = "linux")]
#[test]
fn kr_req_12_07_a_process_that_has_ended_gives_an_empty_reading_that_names_nothing() {
    let mut child = start_yes(&[b"yes", b"/opt/agent/cli.js"]);
    let pid = child.id();
    assert!(
        arguments_of(pid).is_some(),
        "a running process gives its arguments"
    );
    child.kill().expect("the child it started ends");
    until("the child is a zombie", || {
        std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
            stat.rsplit_once(')')
                .is_some_and(|(_, rest)| rest.trim_start().starts_with('Z'))
        })
    });
    assert!(
        std::fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|read| read.is_empty()),
        "the kernel reads its command line as nothing"
    );
    assert_eq!(arguments_of(pid), None, "so no arguments are read");
    let _ = child.wait();
}

/// KR-REQ-12.07: the image the look read is compared with the image the process runs after its
/// arguments were read by the bytes of the path, not by the text that shows. Two directories whose
/// names differ only in bytes that are not text hold hard links to one file; they read as one text
/// and are one file by device and inode, so only the bytes tell them apart. A program that executes
/// the one from the other, between the image and the arguments, is not adopted on that look.
/// (macOS reads a path as text and reads none that is not.)
#[cfg(target_os = "linux")]
#[test]
fn kr_req_12_07_an_exec_between_paths_that_differ_only_in_bytes_that_are_not_text_is_refused() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::MetadataExt as _;

    let setup = Setup::new();
    let place = |name: &[u8]| {
        let directory = setup.host.root().join(OsStr::from_bytes(name));
        std::fs::create_dir_all(&directory).expect("a folder");
        let link = directory.join(fixture::COMMAND);
        std::fs::hard_link(&setup.program, &link).expect("a second path to the program's file");
        link
    };
    let first = place(b"d\xff");
    let second = place(b"d\xfe");
    assert_ne!(first, second, "two paths");
    assert_eq!(
        first.display().to_string(),
        second.display().to_string(),
        "which read as one text"
    );
    assert_eq!(
        std::fs::metadata(&first).expect("the first").ino(),
        std::fs::metadata(&second).expect("the second").ino(),
        "and are one file"
    );
    let go = setup.host.root().join("go");
    let started = setup.start_hopping_from(
        &first,
        &[Hop::new(&go, &second, "stand-in", "hop-b")],
        false,
    );
    let foreground = Setup::foreground(&started, Vec::new());

    let told = setup.look_with_stops(
        &foreground,
        vec![at(setup.adoptions.pause_before_arguments(), || {
            setup.hop_to_the_stand_in(&go);
        })],
    );
    assert!(
        told.is_empty(),
        "a program executed by another path of the same file is not adopted: {told:?}"
    );

    let told = setup.adopt(&foreground);
    assert_eq!(told.len(), 1, "the next look adopts it: {told:?}");
    started.end();
}

/// KR-REQ-12.07: the file the look hashed is compared at the end by its whole identity: device and
/// inode, and also its size and its two times. A change of its times after the hash, one that
/// leaves its device, inode and bytes as they were, refuses the look, and the next look reads the
/// file as it is.
#[test]
fn kr_req_12_07_a_change_of_the_times_of_the_image_after_it_was_hashed_refuses_the_look() {
    let setup = Setup::new();
    let started = setup.start();
    let foreground = Setup::foreground(&started, Vec::new());
    let told = setup.look_with_stops(
        &foreground,
        vec![at(setup.adoptions.pause_before_arguments(), || {
            std::fs::File::open(&setup.program)
                .expect("the image opens")
                .set_modified(std::time::SystemTime::now() - Duration::from_secs(3600))
                .expect("its modification time is set");
        })],
    );
    assert!(
        told.is_empty(),
        "a program whose file's times changed after it was hashed is not adopted: {told:?}"
    );
    let told = setup.adopt(&foreground);
    assert_eq!(told.len(), 1, "the next look adopts it: {told:?}");
    started.end();
}

/// KR-REQ-12.07: a write in place to the file the look hashed, after the hash, refuses the look
/// where the system lets a running image be written to. macOS does; Linux refuses the write to a
/// running image (the system's own error, which the case asserts), so on Linux the look is not
/// reached by one.
#[test]
fn kr_req_12_07_a_write_in_place_to_the_image_after_it_was_hashed_refuses_the_look() {
    use std::io::Write as _;

    let setup = Setup::new();
    let started = setup.start();
    let foreground = Setup::foreground(&started, Vec::new());
    let written = std::cell::Cell::new(None);
    let told = setup.look_with_stops(
        &foreground,
        vec![at(setup.adoptions.pause_before_arguments(), || {
            written.set(Some(
                std::fs::OpenOptions::new()
                    .append(true)
                    .open(&setup.program)
                    .and_then(|mut file| file.write_all(&[0]))
                    .map_err(|error| error.kind()),
            ));
        })],
    );
    match written.take().expect("the stop ran its action") {
        Ok(()) => assert!(
            told.is_empty(),
            "a program whose file was written after it was hashed is not adopted: {told:?}"
        ),
        Err(kind) => {
            assert_eq!(
                kind,
                std::io::ErrorKind::ExecutableFileBusy,
                "the system refuses a write to a running image, and says so"
            );
            assert_eq!(
                told.len(),
                1,
                "so nothing changed and it is adopted: {told:?}"
            );
        }
    }
    // macOS lets a running image be written to, so the refusal above is the look's own there.
    #[cfg(target_os = "macos")]
    assert!(
        told.is_empty(),
        "a write to a running image is permitted on macOS and refused by the look"
    );
    started.end();
}

/// KR-REQ-12.07: a process that ends between the image comparison and the second reading of its
/// identity is not adopted: that reading is the step that answers for a process that is gone.
#[test]
fn kr_req_12_07_a_process_that_ended_before_the_second_identity_is_not_adopted() {
    let setup = Setup::new();
    let mut started = setup.start();
    let foreground = Setup::foreground(&started, Vec::new());
    let told = setup.look_with_stops(
        &foreground,
        vec![at(setup.adoptions.pause_before_second_identity(), || {
            started
                .child
                .kill()
                .expect("the child this test started ends");
            started.child.wait().expect("and is collected");
        })],
    );
    assert!(
        told.is_empty(),
        "a process that ended after its image was compared is not adopted: {told:?}"
    );
    assert_eq!(setup.adoptions.adopted(&started.process), None);
}

/// How long a case waits for the child it ended to become a zombie, before it calls that a failure:
/// shorter than the five seconds after which a look stopped at a pause goes on by itself.
const ZOMBIE_WAIT: Duration = Duration::from_secs(3);

/// Holds a child this test started and collects it when dropped, so that no way out of the test, a
/// failed assertion included, leaves it uncollected. The only signal it sends is the one through the
/// child's own handle.
struct Collected(Started);

impl Drop for Collected {
    fn drop(&mut self) {
        let _ = self.0.child.kill();
        let _ = self.0.child.wait();
    }
}

/// Returns whether `pid`, a child of this process that was ended and not collected, is a zombie:
/// on Linux its state is `Z`, and on macOS the kernel reads no arguments of it.
fn is_a_zombie(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
            stat.rsplit_once(')')
                .is_some_and(|(_, rest)| rest.trim_start().starts_with('Z'))
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        arguments_of(pid).is_none()
    }
}

/// KR-REQ-12.07: a process that ends after its arguments were read and is not yet collected, a
/// zombie when the look asks whether it still runs, is not adopted. The kernel keeps its start
/// identity but no longer names its image, so only the test that it still runs refuses it.
#[test]
fn kr_req_12_07_a_process_that_became_a_zombie_before_the_test_that_it_still_runs_is_not_adopted() {
    let setup = Setup::new();
    let mut started = Collected(setup.start());
    let foreground = Setup::foreground(&started.0, Vec::new());
    let pid = started.0.child.id();
    let told = setup.look_with_stops(
        &foreground,
        vec![at(setup.adoptions.pause_after_arguments(), || {
            started
                .0
                .child
                .kill()
                .expect("the child this test started ends");
            let ended = std::time::Instant::now();
            while !is_a_zombie(pid) {
                assert!(
                    ended.elapsed() < ZOMBIE_WAIT,
                    "the child did not become a zombie within {ZOMBIE_WAIT:?} of its end"
                );
                std::thread::sleep(Duration::from_millis(2));
            }
        })],
    );
    assert!(
        is_a_zombie(pid),
        "the child is still an uncollected zombie when the look ends"
    );
    assert!(
        told.is_empty(),
        "a process that ended before the test that it still runs is not adopted: {told:?}"
    );
    assert_eq!(setup.adoptions.adopted(&started.0.process), None);
}

/// KR-REQ-12.07, a stated limit: a program whose file is replaced before the look opens it. Linux
/// opens the image the process runs and reads its path afterwards with the suffix that says it is
/// deleted, so the look refuses it and no later look recognises it. macOS opens and compares the
/// path, which now names the replacement, so both file checks name the replacement and the look
/// adopts the running program with the replacement's digest.
#[test]
fn kr_req_12_07_a_replacement_before_the_image_is_opened_is_named_by_both_checks() {
    let setup = Setup::new();
    let started = setup.start();
    let foreground = Setup::foreground(&started, Vec::new());
    let told = setup.look_with_stops(
        &foreground,
        vec![at(setup.adoptions.pause_before_reading(), || {
            replace_with_other_bytes(&setup.program);
        })],
    );
    #[cfg(target_os = "linux")]
    {
        assert!(
            told.is_empty(),
            "the image the process runs no longer has the path it was read as: {told:?}"
        );
        assert!(
            setup.adoptions.look(&foreground).is_empty(),
            "and a later look recognises no program at the path that reads as deleted"
        );
    }
    #[cfg(target_os = "macos")]
    {
        let replacement = digest_of(&setup.program);
        assert_eq!(told.len(), 1, "the look adopts the program: {told:?}");
        let profile = setup
            .broker
            .profile_of(told[0].application_instance_id)
            .expect("its profile");
        assert_eq!(
            profile.binary.digest, replacement,
            "with the digest of the file the path names, which is not the image that runs"
        );
    }
    started.end();
}
