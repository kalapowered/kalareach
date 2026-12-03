//! The control daemon stops, before it serves or makes anything, when its security library cannot
//! start.
//!
//! The test build of the daemon fails its start when `KR_TEST_CRYPTO_DOWN` names the file it runs
//! from, so a case fails one daemon and no other. Each case runs the real daemon program, placed in
//! a host tree of its own, and compares what it wrote with the words themselves. The daemon a case
//! starts is the only process it ends.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use kr_ipc::testing::started_environment::StartedEnvironment;

mod teardown;

/// The variable that names the program image whose start fails.
const DOWN: &str = "KR_TEST_CRYPTO_DOWN";

/// What the person is told, for the host or a part of it that the host starts.
const SENTENCE: &str = "This copy of KalaReach cannot start its security library, so it did not run and changed nothing. You can start the host again; if this message comes back, get help at reach.kala.to/support.";

/// The line under it.
const DETAIL: &str = "libsodium could not initialise (sodium_init returned -1)";

/// How long a daemon is given to end where the case expects it to. It fails when the daemon does not
/// end, and says nothing about how long the daemon needs.
const BOUND: Duration = Duration::from_secs(20);

/// A daemon this case started. It is ended when the case ends, however the case ended.
struct Started {
    child: Child,
    tree: teardown::Holder,
}

impl Drop for Started {
    fn drop(&mut self) {
        // Nothing here may panic: this can run while a case is already failing.
        let ended = self.child.kill().and_then(|()| self.child.wait());
        if let Err(error) = ended {
            self.tree.hold(format!(
                "the daemon this case started could not be established as ended: {error}"
            ));
        }
    }
}

/// A host tree of the case's own, with the daemon program placed in it.
struct Host {
    program: PathBuf,
    /// Last, so it goes last.
    tree: teardown::Tree,
}

impl Host {
    fn create() -> Self {
        let tree = teardown::Tree::create();
        let program = tree.root().join("kr-controller");
        kr_ipc::testing::place_and_start_once(
            Path::new(env!("CARGO_BIN_EXE_kr-controller-held")),
            &program,
            &["--version"],
        );
        Self { program, tree }
    }

    /// The arguments a daemon needs to start on this tree, with its keys in the tree.
    fn arguments(&self) -> Vec<String> {
        let environment = self.tree.environment();
        vec![
            "--runtime-dir".to_owned(),
            environment.runtime_root().display().to_string(),
            "--state-dir".to_owned(),
            environment.state_root().display().to_string(),
            "--secret-store".to_owned(),
            "file".to_owned(),
        ]
    }

    /// `program` with `arguments`, in an environment of this tree's own, and with its start failed
    /// for the file `program` when `down` is set.
    fn command(&self, program: &Path, arguments: &[String], down: bool) -> Command {
        let mut command = Command::new(program);
        StartedEnvironment::within(self.tree.root()).apply(&mut command);
        command.args(arguments).stdin(Stdio::null());
        if down {
            let image = std::fs::canonicalize(program).expect("the daemon's own file");
            command.env(DOWN, image);
        }
        command
    }

    /// Starts this tree's daemon with the arguments it needs, its output going to two files of the
    /// tree.
    fn start(&self, down: bool) -> Started {
        let open = |name: &str| {
            std::fs::File::create(self.tree.root().join(name)).expect("a file for the output")
        };
        let child = self
            .command(&self.program, &self.arguments(), down)
            .stdout(open("daemon.out"))
            .stderr(open("daemon.err"))
            .spawn()
            .expect("starts the daemon");
        Started {
            child,
            tree: self.tree.holder(),
        }
    }

    /// Runs `program` with `arguments` to its end, on a tree of its own.
    fn run(&self, program: &Path, arguments: &[String], down: bool) -> Output {
        self.command(program, arguments, down)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("starts the program")
            .wait_with_output()
            .expect("the program ends")
    }

    /// What the daemon wrote to the file `name` of the tree.
    fn written(&self, name: &str) -> String {
        String::from_utf8_lossy(&std::fs::read(self.tree.root().join(name)).unwrap_or_default())
            .into_owned()
    }

    /// Everything under the runtime and state directories, as paths.
    fn listing(&self) -> Vec<PathBuf> {
        fn walk(folder: &Path, into: &mut Vec<PathBuf>) {
            let Ok(entries) = std::fs::read_dir(folder) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                into.push(path.clone());
                if path.is_dir() {
                    walk(&path, into);
                }
            }
        }
        let environment = self.tree.environment();
        let mut found = Vec::new();
        walk(environment.runtime_root(), &mut found);
        walk(environment.state_root(), &mut found);
        found.sort();
        found
    }
}

/// Waits until `daemon` has ended or `stop` says that it should be left, within the bound, and gives
/// its status when it ended.
fn ended_within(daemon: &mut Started, stop: impl Fn() -> bool) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + BOUND;
    loop {
        if let Some(status) = daemon
            .child
            .try_wait()
            .expect("the daemon can be waited for")
        {
            return Some(status);
        }
        if stop() || Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A daemon that cannot start its library says why in three lines, the last of which names its own
/// process, writes nothing on standard output, and ends with status 69.
#[test]
fn a_daemon_whose_library_cannot_start_logs_why_and_stops_with_status_69() {
    let host = Host::create();
    let mut daemon = host.start(true);
    let pid = daemon.child.id();
    let status = ended_within(&mut daemon, || false);
    assert_eq!(
        status.and_then(|status| status.code()),
        Some(69),
        "the daemon had not ended within {BOUND:?}, or ended otherwise; it wrote: {}",
        host.written("daemon.err")
    );
    assert_eq!(
        host.written("daemon.err"),
        format!(
            "kr-controller: {SENTENCE}\nkr-controller: detail: {DETAIL}\nkr-controller: its \
             security library did not start (process {pid})\n"
        )
    );
    assert_eq!(host.written("daemon.out"), "");
}

/// A daemon that cannot start its library makes nothing: no socket, no lock, no store and no key
/// of its identity, so what stands in the runtime and state directories is what stood before.
#[test]
fn a_daemon_whose_library_cannot_start_makes_no_socket_lock_store_or_identity() {
    let host = Host::create();
    let before = host.listing();
    let mut daemon = host.start(true);
    // A daemon that goes on is left as soon as it has made something, so that what it made stands
    // still while it is read.
    let ended = ended_within(&mut daemon, || host.listing() != before);
    if ended.is_none() {
        daemon.child.kill().expect("the daemon is ended");
        daemon.child.wait().expect("the daemon is collected");
    }
    assert_eq!(
        host.listing(),
        before,
        "the daemon made files; it ended: {ended:?}; it wrote: {}",
        host.written("daemon.err")
    );
}

/// What asks for no daemon is answered as it is with a library that starts, and the starter is left
/// alone: the check stands after the parse and after the starter's branch.
#[test]
fn a_daemon_answers_its_version_and_leaves_the_starter_alone_when_its_library_cannot_start() {
    let host = Host::create();
    let version = ["--version".to_owned()];
    let starter = [
        "--starter".to_owned(),
        "--runtime-dir".to_owned(),
        host.tree.environment().runtime_root().display().to_string(),
        "--state-dir".to_owned(),
        host.tree.environment().state_root().display().to_string(),
    ];
    for arguments in [&version[..], &starter[..]] {
        let started = host.run(&host.program, arguments, false);
        let down = host.run(&host.program, arguments, true);
        assert_eq!(down.status, started.status, "{arguments:?}");
        assert_eq!(down.stdout, started.stdout, "{arguments:?}");
        assert_eq!(down.stderr, started.stderr, "{arguments:?}");
    }
    let version = host.run(&host.program, &version, true);
    assert_eq!(version.status.code(), Some(0));
    assert!(
        String::from_utf8_lossy(&version.stdout).starts_with("kr-controller "),
        "{}",
        String::from_utf8_lossy(&version.stdout)
    );
    let starter = host.run(&host.program, &starter, true);
    assert_eq!(starter.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&starter.stderr).contains("--starter runs only on Windows"),
        "{}",
        String::from_utf8_lossy(&starter.stderr)
    );
}

/// A daemon of a release that is being removed says that, and does not say that its library cannot
/// start, where it cannot: the release's hold comes first.
#[test]
fn a_daemon_of_a_release_being_removed_says_the_holds_refusal() {
    let host = Host::create();
    let store = kr_ipc::install::Store::at(host.tree.root().join("store"));
    store.create_directories().expect("the store's directories");
    std::fs::write(store.record(), "{}\n").expect("the store's record");
    let removing = store.trash().join("a-release-leaving").join("bin");
    std::fs::create_dir_all(&removing).expect("the release's place in the trash");
    let program = removing.join("kr-controller");
    kr_ipc::testing::place_program(&host.program, &program);

    let refused = host.run(&program, &host.arguments(), true);
    let said = String::from_utf8_lossy(&refused.stderr).into_owned();
    assert_eq!(refused.status.code(), Some(1), "{said}");
    assert!(
        said.contains("is being removed from this host"),
        "the hold's own refusal: {said}"
    );
    assert!(!said.contains(SENTENCE), "{said}");
    assert!(!said.contains(DETAIL), "{said}");
    assert!(refused.stdout.is_empty());
}
