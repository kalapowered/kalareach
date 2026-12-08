//! `kr host uninstall`: what it removes, what it keeps and what it refuses.
//!
//! Every case works in a host tree of its own, whose home folder, state root and store lie inside
//! the case's own temporary folder. The `kr` a case runs has that tree for its whole world, and one
//! folder of the case's own as its whole search path, which holds recording stand-ins for every
//! service manager program and nothing else. No case reaches the machine's own service manager,
//! login manager or files, and no case signals or ends a process: a program that a case starts
//! ends by itself.

#![cfg(unix)]
#![allow(dead_code, unused_imports)]

mod stored_formats;
mod support;
#[path = "../../kr-controller/tests/teardown/mod.rs"]
mod teardown;
#[cfg(target_os = "linux")]
#[path = "support/user_manager.rs"]
mod user_manager;

include!("support/update_harness.rs");

use kr_cli::uninstall::{Remover, Target, refusal, refusal_for, removal_line};

/// What a command said, on standard error and on standard output.
fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    )
}

/// The stand-in for a program of a service manager or login manager that a `kr` can start by
/// name, and for `sudo`: it records its call and refuses.
const REFUSING: &str = r#"#!/bin/sh
echo "@NAME@ $*" >> "@CALLS@"
exit 1
"#;

/// The stand-in for `loginctl`: lingering is a word in a file.
const LOGINCTL: &str = r#"#!/bin/sh
echo "loginctl $*" >> "@CALLS@"
while [ "$#" -gt 0 ]; do
  case "$1" in
    --no-pager|--no-ask-password) shift ;;
    *) break ;;
  esac
done
case "$1" in
  show-user) read -r value < "@LINGER@"; echo "$value"; exit 0 ;;
  enable-linger) echo yes > "@LINGER@"; exit 0 ;;
  disable-linger) echo no > "@LINGER@"; exit 0 ;;
  *) exit 1 ;;
esac
"#;

/// The programs the folder of a case holds: a stand-in for each program of a service manager or
/// login manager that a `kr` starts by name, and for `sudo`. The macOS manager is started by its
/// full path, which no search path reaches. The stand-ins use only the shell's own commands, so
/// the folder links no tool of the system.
const STAND_INS: [&str; 3] = ["loginctl", "sudo", "systemctl"];

/// The folder that is the whole search path of every `kr` a case starts, and what its stand-ins
/// keep.
struct Tools {
    folder: PathBuf,
    calls: PathBuf,
    linger: PathBuf,
}

impl Tools {
    /// Makes the folder and its stand-ins inside `root`.
    fn made_in(root: &Path) -> Self {
        use std::os::unix::fs::PermissionsExt as _;
        let tools = Self {
            folder: root.join("tools"),
            calls: root.join("calls.log"),
            linger: root.join("linger-setting"),
        };
        std::fs::create_dir_all(&tools.folder).expect("the tools folder");
        std::fs::write(&tools.linger, "no\n").expect("the lingering setting");
        for name in STAND_INS {
            let template = if name == "loginctl" {
                LOGINCTL
            } else {
                REFUSING
            };
            let text = template
                .replace("@NAME@", name)
                .replace("@CALLS@", &tools.calls.display().to_string())
                .replace("@LINGER@", &tools.linger.display().to_string());
            let file = tools.folder.join(name);
            std::fs::write(&file, text).expect("a stand-in");
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755))
                .expect("a mode");
        }
        tools
    }

    /// The names of what the folder holds, in order.
    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&self.folder)
            .expect("the tools folder")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// Every call the stand-ins recorded, in order.
    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(&self.calls)
            .unwrap_or_default()
            .lines()
            .map(|line| line.trim().to_owned())
            .collect()
    }

    /// How many recorded calls name `word`.
    fn called(&self, word: &str) -> usize {
        self.calls()
            .iter()
            .filter(|line| line.contains(word))
            .count()
    }

    /// What the stand-in for `loginctl` holds as the lingering setting.
    fn lingering(&self) -> String {
        std::fs::read_to_string(&self.linger)
            .unwrap_or_default()
            .trim()
            .to_owned()
    }

    /// Starts `program` by name with the folder as its whole search path.
    fn call(&self, program: &str) -> std::io::Result<std::process::ExitStatus> {
        Command::new(program)
            .env_clear()
            .env("PATH", &self.folder)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
    }
}

/// A host tree whose store holds one release that is current, the home folder a `kr` of it is
/// given, and the folder that is the whole search path of every `kr` a case starts.
struct World {
    host: Host,
    home: PathBuf,
    first: Assembled,
    tools: Tools,
}

impl World {
    fn new() -> Self {
        let host = Host::create();
        let first = Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1);
        host.put(&first);
        host.switch(first.name());
        let home = StartedEnvironment::within(host.tree.root())
            .home()
            .to_path_buf();
        let tools = Tools::made_in(host.tree.root());
        Self {
            host,
            home,
            first,
            tools,
        }
    }

    /// The program of the release that is current, which holds its own release as it runs.
    fn installed_kr(&self) -> PathBuf {
        self.host.program(self.first.name(), Program::Kr)
    }

    /// The program this workspace built, which is no release of any store.
    fn loose_kr() -> PathBuf {
        PathBuf::from(env!("CARGO_BIN_EXE_kr"))
    }

    fn state_root(&self) -> PathBuf {
        self.host.tree.paths().state_root().to_path_buf()
    }

    /// A temporary folder of the case's own, which the copy of a program is made in.
    fn temporary(&self) -> PathBuf {
        self.host.scratch("temporary")
    }

    /// A command that runs `program` with `arguments` as the case's person: the case's own
    /// temporary folder, and the folder of stand-ins as the whole search path.
    fn command(&self, program: &Path, arguments: &[&str]) -> Command {
        let mut command = self.host.command(program, arguments);
        command
            .env("PATH", &self.tools.folder)
            .env("TMPDIR", self.temporary())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    /// Runs `program` with `arguments` as the case's person, and ends it at five minutes.
    fn run(&self, program: &Path, arguments: &[&str]) -> Output {
        let child = self
            .command(program, arguments)
            .spawn()
            .expect("the program starts");
        finish_within(child, Duration::from_secs(300))
    }

    /// As [`Self::run`], with `answer` on the program's standard input, which is then closed.
    fn run_answering(&self, program: &Path, arguments: &[&str], answer: &str) -> Output {
        use std::io::Write as _;
        let mut command = self.command(program, arguments);
        command.stdin(Stdio::piped());
        let mut child = command.spawn().expect("the program starts");
        let mut input = child.stdin.take().expect("a pipe to the program");
        // A program that has already ended has no use for an answer.
        let _ = input.write_all(answer.as_bytes());
        drop(input);
        finish_within(child, Duration::from_secs(300))
    }

    /// Runs `program` with `arguments` on a terminal of the case's own, as the case's person.
    /// `before` is typed before the program starts; `answer`, where there is one, is typed once the
    /// program has asked its question. Returns everything the terminal showed, and whether the
    /// program ended with success within the bound; a program that does not end in time fails the
    /// case.
    #[cfg(target_os = "linux")]
    fn on_a_terminal(
        &self,
        program: &Path,
        arguments: &[&str],
        before: &str,
        answer: Option<&str>,
    ) -> (String, bool) {
        use std::io::{Read as _, Write as _};
        use std::sync::{Arc, Mutex, PoisonError};
        let pair = portable_pty::native_pty_system()
            .openpty(portable_pty::PtySize {
                rows: 24,
                cols: 200,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("opens a terminal");
        let template = self.command(program, arguments);
        let mut builder = portable_pty::CommandBuilder::new(program);
        builder.env_clear();
        for (name, value) in template.get_envs() {
            if let Some(value) = value {
                builder.env(name, value);
            }
        }
        for argument in arguments {
            builder.arg(argument);
        }
        let mut typing = pair.master.take_writer().expect("a writer");
        if !before.is_empty() {
            typing
                .write_all(before.as_bytes())
                .and_then(|()| typing.flush())
                .expect("types ahead");
        }
        let mut child = pair
            .slave
            .spawn_command(builder)
            .expect("the program starts");
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().expect("a reader");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let collected = Arc::clone(&seen);
        let collector = std::thread::spawn(move || {
            let mut buffer = [0_u8; 4096];
            while let Ok(read) = reader.read(&mut buffer) {
                if read == 0 {
                    break;
                }
                collected
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .extend_from_slice(&buffer[..read]);
            }
        });
        let shown = || {
            String::from_utf8_lossy(&seen.lock().unwrap_or_else(PoisonError::into_inner))
                .replace("\r\n", "\n")
        };
        let started = Instant::now();
        let mut answered = answer.is_none();
        let status = loop {
            if !answered && shown().contains("[y/N]") {
                if let Some(answer) = answer {
                    typing
                        .write_all(answer.as_bytes())
                        .and_then(|()| typing.flush())
                        .expect("types the answer");
                }
                answered = true;
            }
            if let Some(status) = child.try_wait().expect("the program's state") {
                break status;
            }
            assert!(
                started.elapsed() < Duration::from_secs(200),
                "the program did not end: {}",
                shown()
            );
            std::thread::sleep(Duration::from_millis(50));
        };
        drop(typing);
        drop(pair.master);
        drop(collector);
        (shown(), status.success())
    }

    /// Makes a session of the daemon that this case's host runs, with the release's `kr` and the
    /// case's search path, and returns its display number.
    fn new_session(&self) -> String {
        let cwd = self.host.tree.root().display().to_string();
        let shell = default_shell();
        let created = self.run(
            &self.host.store.stable(Program::Kr),
            &[
                "new",
                "--shell-mode",
                "native_compat",
                "--invisible",
                "--headless",
                "--cwd",
                &cwd,
                "--shell",
                &shell,
                "--startup",
                "interactive",
                "--json",
            ],
        );
        assert!(created.status.success(), "kr new: {}", text(&created));
        let said: Value = serde_json::from_slice(&created.stdout).expect("kr printed JSON");
        said["display_number"].to_string()
    }

    /// Writes the record that setup keeps, naming `profile` as the file that holds the search path
    /// block.
    fn setup_record_names(&self, profile: &Path) {
        std::fs::create_dir_all(self.state_root()).expect("the state root");
        let record = format!(
            "{{\"version\":1,\"steps\":{{}},\"path_files\":[{}]}}",
            serde_json::to_string(&profile.display().to_string()).expect("a path as text")
        );
        std::fs::write(self.state_root().join("setup.json"), record).expect("the record");
    }

    /// Publishes the descriptor of a worker whose process is the case's own, which runs, with
    /// nothing listening at its endpoint.
    fn publish_silent_worker(&self) {
        use kr_protocol::ids::{SessionEpoch, SessionId};
        use kr_protocol::session::DisplayNumber;
        let paths = self.host.tree.paths();
        let id = paths
            .open_environment_id()
            .expect("an environment identity");
        let environment = paths.environment(id);
        std::fs::create_dir_all(environment.descriptors_dir()).expect("the descriptors folder");
        let session_id = SessionId::new(kr_ipc::new_uuid());
        let display = DisplayNumber::new(1);
        let boot = kr_ipc::identity::boot_identity().expect("a boot identity");
        let process =
            kr_ipc::identity::current_process_start_identity().expect("a process identity");
        let identity = kr_ipc::verify::WorkerIdentity::generate(
            session_id,
            SessionEpoch::V1,
            boot.clone(),
            process.clone(),
            kr_protocol::hello::PROTOCOL_VERSION,
        )
        .expect("a worker identity");
        let descriptor = kr_protocol::worker::WorkerDescriptor {
            session_id,
            session_epoch: SessionEpoch::V1,
            environment_id: id,
            display_number: display,
            boot_identity: boot,
            process_start_identity: process,
            protocol_version: kr_protocol::hello::PROTOCOL_VERSION,
            endpoint: environment
                .worker_endpoint(display)
                .expect("an endpoint")
                .as_text(),
            worker_public_key: *identity.public_key(),
            worker_profile: kr_protocol::identity::WorkerProfile::HeadlessUser,
            published_at_ms: kr_protocol::scalars::TimestampMs::new(0),
        };
        kr_ipc::descriptor::publish(&environment, &descriptor).expect("publishes the descriptor");
    }
}

/// The block that setup appends for the folder of the program these cases run, written by setup's
/// own function.
fn block() -> String {
    let program = World::loose_kr();
    kr_cli::setup::path::block(
        kr_cli::setup::path::Syntax::Posix,
        program.parent().expect("the program's folder"),
    )
    .expect("a block for the program's folder")
}

/// the removers run in the order the design gives: the sessions, the agents' hook entries, the
/// login item and the service definition while the daemon runs, lingering, the daemon, the shell
/// entry, the search path block and the terminal profile.
#[test]
fn the_removers_run_in_the_order_of_the_design() {
    let names: Vec<&str> = Remover::ORDER
        .iter()
        .map(|remover| remover.name())
        .collect();
    assert_eq!(
        names,
        [
            "sessions",
            "agents' hook entries",
            "login item",
            "service definition",
            "lingering",
            "control daemon",
            "shell entry",
            "search path block",
            "terminal profile",
        ]
    );
}

/// root is refused, and a user is not.
#[test]
fn root_is_refused_before_anything_is_read() {
    let words = |line: &[&str]| -> Vec<std::ffi::OsString> {
        line.iter().map(std::ffi::OsString::from).collect()
    };
    let uninstall = words(&["kr", "--json", "host", "uninstall", "--yes"]);
    assert!(refusal_for(&uninstall, true).is_some(), "root is refused");
    assert!(refusal_for(&uninstall, false).is_none(), "a user is not");
    assert!(
        refusal_for(&words(&["kr", "host", "status"]), true).is_none(),
        "another command is not asked"
    );
    assert!(refusal(true).is_some(), "root is refused");
    assert!(refusal(false).is_none(), "a user is not");
}

/// the order of the refusal: where the account is number 0 (a user namespace that `bwrap` makes,
/// with a process namespace of its own), the built `kr` refuses `host uninstall` with its sentence,
/// and nothing is made under the case's tree before it does. It fails where the namespaces cannot
/// be made, and never passes without a run. The job runs its test program directly, since a
/// namespace made inside another namespace form may be refused.
#[cfg(target_os = "linux")]
#[test]
#[ignore = "needs `bwrap` and a user namespace that this account may create through it, which some Linux distributions deny an unprivileged account by default; run it with --ignored --exact where one is allowed"]
fn root_is_refused_before_anything_is_made_where_the_account_maps_to_root() {
    const BWRAP: &str = "/usr/bin/bwrap";
    // The account is number 0 in a user namespace, with a process namespace of its own, so that
    // nothing the program could reach with a signal lies outside the case.
    const NAMESPACE: [&str; 11] = [
        "--unshare-user",
        "--uid",
        "0",
        "--gid",
        "0",
        "--unshare-pid",
        "--die-with-parent",
        "--bind",
        "/",
        "/",
        "--proc",
    ];
    const FILE_SYSTEM: [&str; 3] = ["/proc", "--dev", "/dev"];
    let given = Command::new(BWRAP)
        .args(NAMESPACE)
        .args(FILE_SYSTEM)
        .arg("/usr/bin/true")
        .output();
    assert!(
        given.as_ref().is_ok_and(|probe| probe.status.success()),
        "this host does not give this account a user and process namespace through bwrap, so \
         this check cannot run here: {given:?}"
    );
    let world = World::new();
    // The case's own temporary folder is made now, so that making it is not a change that the
    // listing below mistakes for the program's.
    world.temporary();
    let listing = |root: &Path| {
        let mut names = std::collections::BTreeSet::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(folder) = pending.pop() {
            for entry in std::fs::read_dir(&folder).expect("a folder").flatten() {
                names.insert(entry.path());
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    pending.push(entry.path());
                }
            }
        }
        names
    };
    let before = listing(world.host.tree.root());
    let kr = World::loose_kr().display().to_string();
    let mut arguments: Vec<&str> = NAMESPACE.into_iter().chain(FILE_SYSTEM).collect();
    arguments.extend([kr.as_str(), "host", "uninstall", "--yes"]);
    let refused = world.run(Path::new(BWRAP), &arguments);
    assert_eq!(
        listing(world.host.tree.root()),
        before,
        "nothing was made before the refusal: {}",
        text(&refused)
    );
    assert!(!refused.status.success(), "{}", text(&refused));
    assert!(
        text(&refused).contains("does not run as root"),
        "{}",
        text(&refused)
    );
}

/// a worker that runs and does not answer is live: the descriptor names the case's own process,
/// which runs, and nothing listens at its endpoint. The command stops before it removes anything.
#[test]
fn a_worker_that_runs_and_does_not_answer_is_live() {
    let world = World::new();
    world.publish_silent_worker();
    let refused = world.run(&world.installed_kr(), &["host", "uninstall", "--yes"]);
    assert!(!refused.status.success(), "{}", text(&refused));
    assert!(
        text(&refused).contains("has live sessions"),
        "{}",
        text(&refused)
    );
    assert!(world.host.store.is_store(), "the store is whole");
}

/// What a `kr close` that never answers does: it says where it started, then it is the program
/// that waits for two minutes, so it holds nothing else. The text of `@STARTED@` is the file that
/// holds its process number.
#[cfg(target_os = "linux")]
const HANGING_CLOSE: &str = "#!/bin/sh\necho $$ > \"@STARTED@\"\nexec /bin/sleep 120\n";

/// Whether the process `pid` is no longer running: it is gone from the process table, or it has
/// ended and only waits to be collected by a parent that has gone.
#[cfg(target_os = "linux")]
fn has_stopped_running(pid: u32) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(stat) => stat
            .rsplit(')')
            .next()
            .is_some_and(|rest| rest.trim_start().starts_with('Z')),
    }
}

/// a `kr close` that never answers does not hold the command for longer than its bound: the
/// command ends it, says that the sessions are still live and stops, and the program it started is
/// no longer running when the command has ended. The program under test is a copy of `kr` that lies
/// beside a stand-in named `kr`, which it takes for its own release's `kr close`. Only the build
/// host runs this case, since the process table is read from `/proc`.
#[cfg(target_os = "linux")]
#[test]
fn a_close_that_never_answers_is_ended_at_its_bound() {
    use std::os::unix::fs::PermissionsExt as _;
    let world = World::new();
    world.publish_silent_worker();
    let folder = world.host.scratch("hanging-close");
    let started = folder.join("started");
    let program = folder.join("kr-under-test");
    std::fs::copy(World::loose_kr(), &program).expect("a copy of kr");
    let stand_in = folder.join("kr");
    std::fs::write(
        &stand_in,
        HANGING_CLOSE.replace("@STARTED@", &started.display().to_string()),
    )
    .expect("the stand-in for kr close");
    std::fs::set_permissions(&stand_in, std::fs::Permissions::from_mode(0o755)).expect("a mode");
    let ended = world.run(&program, &["host", "uninstall", "--yes", "--end-sessions"]);
    assert!(!ended.status.success(), "{}", text(&ended));
    assert!(
        text(&ended).contains("did not end within"),
        "the sessions are still live and the command says so: {}",
        text(&ended)
    );
    let pid: u32 = std::fs::read_to_string(&started)
        .expect("the stand-in for kr close was started")
        .trim()
        .parse()
        .expect("a process number");
    let limit = Instant::now() + Duration::from_secs(10);
    while !has_stopped_running(pid) {
        assert!(
            Instant::now() < limit,
            "the close that never answers still runs as process {pid}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// another environment that the store records is named and left alone: its folders and data stay,
/// they are listed as its own with their removal lines, and this host's entries go.
#[test]
fn another_environment_of_the_store_is_named_and_left_alone() {
    let world = World::new();
    let runtime = world.host.scratch("other-runtime");
    let state = world.host.scratch("other-state");
    // A host's own roots are owner-only folders, which its program insists on.
    for folder in [&runtime, &state] {
        std::fs::set_permissions(folder, std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .expect("an owner-only folder");
    }
    let other = kr_ipc::paths::HostPaths::new(&runtime, &state).expect("the other roots");
    let other_id = other.open_environment_id().expect("an identity");
    let folders = other.environment(other_id);
    folders.create_state_dir().expect("the state folder");
    std::fs::write(folders.state_dir().join("data"), "theirs").expect("their data");
    world
        .host
        .store
        .record_roots(&runtime, &state)
        .expect("the store records the roots");
    let removed = world.run(&world.installed_kr(), &["host", "uninstall", "--yes"]);
    assert!(removed.status.success(), "{}", text(&removed));
    assert!(
        folders.state_dir().join("data").is_file(),
        "their data stays"
    );
    let said = text(&removed);
    assert!(
        said.contains(&format!("environment {other_id}")),
        "named: {said}"
    );
    assert!(
        said.contains(&format!("rm -rf -- '{}'", folders.state_dir().display())),
        "listed as theirs, with its line: {said}"
    );
}

/// a record that names a target outside this account's own is not handed to its remover: the
/// target is left, the record stays, the step says so, and the command fails. One such record of
/// the login item and one of the service definition.
#[test]
fn a_record_that_names_a_target_outside_the_account_is_not_handed_to_its_remover() {
    let world = World::new();
    let paths = world.host.tree.paths();
    let id = paths
        .open_environment_id()
        .expect("an environment identity");
    paths
        .environment(id)
        .create_state_dir()
        .expect("the state folder, owner-only as a host's own is");
    let state = paths.environment(id).state_dir().to_path_buf();
    let target = world
        .host
        .scratch("outside")
        .join("kr-desktop-host-x.plist");
    std::fs::write(&target, "not yours").expect("a file outside");
    let named = serde_json::to_string(&target.display().to_string()).expect("text");
    let login = state.join("desktop-host-login.json");
    let login_record = format!(
        "{{\"version\":1,\"kind\":\"launch_agent\",\"label\":\"kr-desktop-host-x\",\"path\":{named},\"contents\":\"x\",\"pending\":null}}"
    );
    kr_ipc::paths::write_owner_only_file(&login, login_record.as_bytes())
        .expect("the login item's record, owner-only as a host's own is");
    let manager = if cfg!(target_os = "macos") {
        "launchd"
    } else {
        "systemd"
    };
    let service = state.join("controller-service.json");
    let service_record = format!(
        "{{\"version\":1,\"manager\":\"{manager}\",\"label\":\"kr-controller-{id}\",\"domain\":null,\"path\":{named},\"contents\":\"x\"}}"
    );
    kr_ipc::paths::write_owner_only_file(&service, service_record.as_bytes())
        .expect("the service definition's record, owner-only as a host's own is");
    let refused = world.run(&World::loose_kr(), &["host", "uninstall", "--yes"]);
    assert!(!refused.status.success(), "{}", text(&refused));
    let said = text(&refused);
    for kind in [
        "the record of the login item",
        "the record of the service definition",
    ] {
        assert!(said.contains(kind), "{kind}: {said}");
    }
    assert_eq!(
        std::fs::read_to_string(&target).expect("reads"),
        "not yours",
        "the target outside is as it was"
    );
    assert!(login.is_file() && service.is_file(), "the records stay");
}

/// A path as the records of the shell entries and of the terminal profiles keep it: its own bytes
/// in hexadecimal.
fn recorded_path(path: &Path) -> String {
    use std::os::unix::ffi::OsStrExt as _;
    path.as_os_str()
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// the record of the shell entries is handed to the remover only where every file it names is in
/// the home folder: an entry in a file outside it stays where it is, the run says why and ends
/// with failure, and the same record naming a file inside the home folder is handed on.
#[test]
fn a_shell_entry_record_that_names_a_file_outside_the_home_is_not_handed_to_its_remover() {
    use kr_shell_integration::host::startup::{
        ENTRY_RECORD_NAME, ENTRY_RECORD_VERSION, MARKER_BEGIN, MARKER_END,
    };
    let world = World::new();
    std::fs::create_dir_all(world.state_root()).expect("the state root");
    let entry = format!("export KEEP=1\n{MARKER_BEGIN}\nsource /somewhere\n{MARKER_END}\n");
    let record_naming = |file: &Path| {
        let record = serde_json::json!({
            "version": ENTRY_RECORD_VERSION,
            "entries": [{ "shell": "zsh", "path": recorded_path(file) }],
        });
        kr_ipc::paths::write_owner_only_file(
            &world.state_root().join(ENTRY_RECORD_NAME),
            record.to_string().as_bytes(),
        )
        .expect("the record of the shell entries");
    };
    let outside = world.host.scratch("outside").join("startup-file");
    std::fs::write(&outside, &entry).expect("a startup file outside the home");
    record_naming(&outside);
    let refused = world.run(&World::loose_kr(), &["host", "uninstall", "--yes"]);
    assert!(!refused.status.success(), "{}", text(&refused));
    assert!(
        text(&refused).contains("the record of the shell entries"),
        "{}",
        text(&refused)
    );
    assert_eq!(
        std::fs::read_to_string(&outside).expect("reads"),
        entry,
        "the file outside the home is as it was"
    );
    let inside = world.home.join("startup-file");
    std::fs::write(&inside, &entry).expect("a startup file in the home");
    record_naming(&inside);
    let handed_on = world.run(&World::loose_kr(), &["host", "uninstall", "--yes"]);
    assert!(
        !text(&handed_on).contains("the record of the shell entries"),
        "{}",
        text(&handed_on)
    );
    let left = std::fs::read_to_string(&inside).expect("reads");
    assert!(
        left.contains("export KEEP=1") && !left.contains(MARKER_BEGIN),
        "the entry is taken out of the file in the home and the rest of it stays: {left}"
    );
}

/// the record of the terminal profiles is handed to the remover only where the file it names is in
/// the home folder: a profile file outside it stays where it is and the run says why and ends with
/// failure; a record that names a file inside the home folder is handed on.
#[test]
fn a_terminal_profile_record_that_names_a_file_outside_the_home_is_not_handed_to_its_remover() {
    use kr_shell_integration::host::terminal_profile::ProfileTerminal;
    use kr_shell_integration::host::terminal_profile::record::{
        FileWrote, PROFILE_RECORD_NAME, PROFILE_RECORD_VERSION,
    };
    let world = World::new();
    std::fs::create_dir_all(world.state_root()).expect("the state root");
    let terminal = if cfg!(target_os = "macos") {
        ProfileTerminal::Iterm2
    } else {
        ProfileTerminal::Konsole
    };
    let profile = "a profile that kr wrote\n";
    let record_naming = |file: &Path| {
        let record = serde_json::json!({
            "version": PROFILE_RECORD_VERSION,
            "profiles": [{
                "terminal": terminal,
                "command": ["kr"],
                "wrote": { "file": FileWrote::intending(file, profile, &[]) },
            }],
        });
        kr_ipc::paths::write_owner_only_file(
            &world.state_root().join(PROFILE_RECORD_NAME),
            record.to_string().as_bytes(),
        )
        .expect("the record of the terminal profiles");
    };
    let outside = world.host.scratch("outside").join("profile-file");
    std::fs::write(&outside, profile).expect("a profile file outside the home");
    record_naming(&outside);
    let refused = world.run(&World::loose_kr(), &["host", "uninstall", "--yes"]);
    assert!(!refused.status.success(), "{}", text(&refused));
    assert!(
        text(&refused).contains("the record of the terminal profiles"),
        "{}",
        text(&refused)
    );
    assert_eq!(
        std::fs::read_to_string(&outside).expect("reads"),
        profile,
        "the file outside the home is as it was"
    );
    let inside = world.home.join("profile-file");
    std::fs::write(&inside, profile).expect("a profile file in the home");
    record_naming(&inside);
    let handed_on = world.run(&World::loose_kr(), &["host", "uninstall", "--yes"]);
    assert!(
        !text(&handed_on).contains("the record of the terminal profiles"),
        "{}",
        text(&handed_on)
    );
}

/// the one function that makes a removal command prints the whole line for a path that a shell
/// reads as one word (a space and a non-ASCII letter are allowed), and none for `/`, the home
/// folder, a parent of it, a path with `..` in it, a trailing separator, a backslash, a quote, a
/// `$`, a link, or a path of the wrong kind. The paths are real: a refusal is not for a path
/// that is missing.
#[test]
fn a_removal_command_is_printed_only_for_a_path_that_is_safe_to_name() {
    use std::os::unix::fs::symlink;
    let host = Host::bare();
    let root = host.scratch("table");
    let home = root.join("home");
    let folder = |name: &str| {
        let path = root.join(name);
        std::fs::create_dir_all(&path).expect("a folder");
        path
    };
    std::fs::create_dir_all(&home).expect("the home folder");
    let plain = folder("plain");
    let file = root.join("a file");
    std::fs::write(&file, "x").expect("a file");
    let link = root.join("link");
    symlink(&plain, &link).expect("a link");
    let line = |path: &Path, target: Target| {
        removal_line(path, &home, target).map(|command| command.as_str().to_owned())
    };
    let printed = |path: &Path| Some(format!("rm -rf -- '{}'", path.display()));
    let spaced = folder("two words");
    let accented = folder("caf\u{e9}");
    assert_eq!(line(&plain, Target::Folder), printed(&plain));
    assert_eq!(line(&spaced, Target::Folder), printed(&spaced));
    assert_eq!(line(&accented, Target::Folder), printed(&accented));
    assert_eq!(line(&file, Target::File), printed(&file));
    for (name, path, target) in [
        ("the root", PathBuf::from("/"), Target::Folder),
        ("the home folder", home.clone(), Target::Folder),
        ("a parent of the home folder", root.clone(), Target::Folder),
        (
            "a file where a folder is meant",
            file.clone(),
            Target::Folder,
        ),
        (
            "a folder where a file is meant",
            plain.clone(),
            Target::File,
        ),
        ("a link", link.clone(), Target::Folder),
        (
            "a path with ..",
            plain.join("..").join("plain"),
            Target::Folder,
        ),
        (
            "a trailing separator",
            PathBuf::from(format!("{}/", plain.display())),
            Target::Folder,
        ),
        ("a backslash", folder("back\\slash"), Target::Folder),
        ("a single quote", folder("it's"), Target::Folder),
        ("a dollar sign", folder("$HOME"), Target::Folder),
        ("a line break", folder("two\nlines"), Target::Folder),
        ("a missing path", root.join("missing"), Target::Folder),
        ("a relative path", PathBuf::from("plain"), Target::Folder),
    ] {
        assert_eq!(line(&path, target), None, "no command for {name}");
    }
}

/// every `kr` a case starts has the case's own folder as its whole search path: the folder holds
/// the stand-ins of the service manager programs and nothing else, a call of one is recorded and
/// refused, and a program of the system is not in reach.
#[test]
fn a_kr_of_a_case_reaches_only_the_stand_ins_of_the_service_managers() {
    let world = World::new();
    assert_eq!(world.tools.names(), STAND_INS);
    let command = world.command(&World::loose_kr(), &["host", "uninstall"]);
    let path = command
        .get_envs()
        .find(|(name, _)| *name == "PATH")
        .and_then(|(_, value)| value);
    assert_eq!(
        path,
        Some(world.tools.folder.as_os_str()),
        "the folder is the whole search path"
    );
    let refused = world.tools.call("systemctl").expect("a stand-in starts");
    assert!(
        !refused.success(),
        "a stand-in of a service manager refuses"
    );
    assert_eq!(world.tools.calls(), ["systemctl"]);
    let missing = world
        .tools
        .call("ls")
        .expect_err("a program of the system is not in reach");
    assert_eq!(missing.kind(), std::io::ErrorKind::NotFound);
}

/// without `--yes` the plan is shown and nothing changes.
#[test]
fn without_yes_the_plan_is_shown_and_nothing_changes() {
    let world = World::new();
    let shown = world.run(&world.installed_kr(), &["host", "uninstall"]);
    assert!(shown.status.success(), "{}", text(&shown));
    assert!(
        text(&shown).contains("This is the plan"),
        "{}",
        text(&shown)
    );
    assert!(world.host.store.is_store(), "the store is as it was");
    assert!(
        world
            .host
            .store
            .release_directory(world.first.name())
            .is_dir()
    );
}

/// a full run deletes no folder: the store and its releases stay as they were, the person's data
/// stays, and the end says where the programs stand and prints the one command that removes them.
#[test]
fn a_full_run_deletes_no_folder_and_prints_the_command_for_the_programs() {
    let world = World::new();
    std::fs::create_dir_all(world.state_root()).expect("the state root");
    std::fs::write(world.state_root().join("pairings.keep"), "kept").expect("a data file");
    let root = world.host.store.root().display().to_string();
    let removed = world.run(&world.installed_kr(), &["host", "uninstall", "--yes"]);
    assert!(removed.status.success(), "{}", text(&removed));
    assert!(world.host.store.is_store(), "the store stays whole");
    assert!(
        world
            .host
            .store
            .release_directory(world.first.name())
            .is_dir(),
        "the release stays"
    );
    assert!(
        world.state_root().join("pairings.keep").is_file(),
        "the person's data stays"
    );
    assert!(
        text(&removed).contains(&format!("rm -rf -- '{root}'")),
        "the command that removes the programs is printed: {}",
        text(&removed)
    );
    let copies = std::fs::read_dir(world.temporary())
        .expect("the temporary folder")
        .flatten()
        .count();
    assert_eq!(copies, 0, "no copy of the program was made");
}

/// the search path block goes and every other line of the profile stays.
#[test]
fn the_search_path_block_goes_and_every_other_line_stays() {
    let world = World::new();
    let profile = world.home.join(".profile");
    let others = "alias ll='ls -l'\nexport EDITOR=vi\n";
    std::fs::write(&profile, format!("{others}\n{}", block())).expect("the profile");
    world.setup_record_names(&profile);
    let removed = world.run(&World::loose_kr(), &["host", "uninstall", "--yes"]);
    assert!(removed.status.success(), "{}", text(&removed));
    assert_eq!(std::fs::read_to_string(&profile).expect("reads"), others);
}

/// Control: a profile that is a link out of the home folder, and a recorded file
/// outside it, are left as they are, said, and the command fails.
#[test]
fn a_profile_that_leads_out_of_the_home_folder_is_left_as_it_is() {
    let world = World::new();
    let outside = world.host.scratch("outside").join("real-profile");
    std::fs::write(&outside, format!("export A=1\n\n{}", block())).expect("a file outside");
    let link = world.home.join(".profile");
    std::os::unix::fs::symlink(&outside, &link).expect("a link");
    world.setup_record_names(&link);
    let refused = world.run(&World::loose_kr(), &["host", "uninstall", "--yes"]);
    assert!(!refused.status.success(), "{}", text(&refused));
    assert_eq!(
        std::fs::read_to_string(&outside).expect("reads"),
        format!("export A=1\n\n{}", block()),
        "the file the link leads to is as it was"
    );
    assert!(text(&refused).contains("real-profile") || text(&refused).contains(".profile"));
    // A record that names a file outside the home folder outright.
    world.setup_record_names(&outside);
    let named = world.run(&World::loose_kr(), &["host", "uninstall", "--yes"]);
    assert!(!named.status.success(), "{}", text(&named));
    assert_eq!(
        std::fs::read_to_string(&outside).expect("reads"),
        format!("export A=1\n\n{}", block())
    );
}

/// a session list that cannot be read stops the command before anything is removed.
#[test]
fn an_unreadable_session_inventory_stops_the_removal() {
    use std::os::unix::fs::PermissionsExt as _;
    let world = World::new();
    let profile = world.home.join(".profile");
    std::fs::write(&profile, block()).expect("the profile");
    world.setup_record_names(&profile);
    let paths = world.host.tree.paths();
    let id = paths
        .open_environment_id()
        .expect("an environment identity");
    let descriptors = paths.environment(id).descriptors_dir();
    std::fs::create_dir_all(&descriptors).expect("the descriptors folder");
    std::fs::set_permissions(&descriptors, std::fs::Permissions::from_mode(0o000)).expect("a mode");
    let stopped = world.run(&world.installed_kr(), &["host", "uninstall", "--yes"]);
    // Put the folder back, so that the case's own tree can be removed.
    std::fs::set_permissions(&descriptors, std::fs::Permissions::from_mode(0o700)).expect("a mode");
    assert!(!stopped.status.success(), "{}", text(&stopped));
    assert!(
        text(&stopped).contains("could not be listed"),
        "{}",
        text(&stopped)
    );
    assert_eq!(
        std::fs::read_to_string(&profile).expect("reads"),
        block(),
        "nothing was removed"
    );
    assert!(world.host.store.is_store(), "the store is whole");
}

/// a `kr` that a package manager put on the search path runs the command as itself,
/// admits no release and hands nothing over.
#[test]
fn a_package_managers_kr_runs_uninstall_as_itself() {
    let host = Host::bare();
    let home = StartedEnvironment::within(host.tree.root())
        .home()
        .to_path_buf();
    let tools = Tools::made_in(host.tree.root());
    let release = Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1);
    let tree = host
        .scratch("Cellar")
        .join("kalareach")
        .join(release.name().as_str())
        .join("libexec");
    release.write(&tree);
    start_each_once(&tree);
    let mut command = host.command(
        &tree.join("bin").join(Program::Kr.file_name()),
        &["host", "uninstall"],
    );
    command
        .env("HOME", &home)
        .env("PATH", &tools.folder)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let shown = finish_within(command.spawn().expect("starts"), Duration::from_secs(300));
    assert!(shown.status.success(), "{}", text(&shown));
    assert!(
        text(&shown).contains("This is the plan"),
        "{}",
        text(&shown)
    );
    assert!(!host.store.is_store(), "nothing was admitted");
}

/// live sessions stop the removal unless the person asked to end them. The sessions are those of
/// the case's own daemon: without the option the command says so, removes nothing and leaves the
/// daemon serving; with it the session is closed, the daemon is stopped by the stop command and
/// the store is removed.
#[tokio::test(flavor = "multi_thread")]
async fn live_sessions_stop_the_removal_unless_the_person_asked_to_end_them() {
    // The daemon of this case loads each worker's job into the account's own launchd on a Mac,
    // unless the run asked for that: begin with the stand-down.
    if kr_ipc::testing::account_launchd::stands_down("the daemon start") {
        return;
    }
    let mut world = World::new();
    let controller = world.host.store.stable(Program::Controller);
    let search = world.tools.folder.clone();
    world
        .host
        .start_daemon_with(&controller, &[("PATH", search.as_os_str())], &[])
        .await;
    world.new_session();

    let stopped = world.run(&world.installed_kr(), &["host", "uninstall", "--yes"]);
    assert!(!stopped.status.success(), "{}", text(&stopped));
    assert!(
        text(&stopped).contains("has live sessions"),
        "{}",
        text(&stopped)
    );
    assert!(
        text(&stopped).contains("--end-sessions"),
        "{}",
        text(&stopped)
    );
    assert!(world.host.store.is_store(), "the store is whole");
    assert!(
        world
            .host
            .store
            .release_directory(world.first.name())
            .is_dir()
    );
    assert!(
        answers_for(&world.host.tree).await,
        "the daemon still serves"
    );

    let ended = world.run(
        &world.installed_kr(),
        &["host", "uninstall", "--yes", "--end-sessions"],
    );
    assert!(ended.status.success(), "{}", text(&ended));
    assert!(
        world.host.store.is_store(),
        "the store stays: {}",
        text(&ended)
    );
    assert!(
        !answers_for(&world.host.tree).await,
        "the daemon was stopped"
    );
    // Nothing is changed, stopped or removed through a service manager. The only calls are two
    // reads, each asked by the program that makes a session, never by the uninstall: the daemon
    // asks whether a user manager exists, and the session's worker asks the login manager whether
    // the account has a graphical session. Every other call fails the case.
    let reads = [
        "systemctl --user show --property=Version --value".to_owned(),
        format!(
            "loginctl show-user {} --property=Display",
            rustix::process::getuid().as_raw()
        ),
    ];
    let calls = world.tools.calls();
    assert!(
        calls.iter().all(|call| reads.contains(call)),
        "a service manager call that is no read of the two that are listed: {calls:?}"
    );
}

/// the agents' hook entries go through the daemon, by the record of the installation that wrote
/// them, and what a person wrote beside them stays. Where the daemon does not run the step leaves
/// the entries as they were and names the command that takes them out later; with the daemon
/// running again the same command takes them out.
#[tokio::test(flavor = "multi_thread")]
async fn the_agents_hook_entries_go_by_their_record_and_stay_where_the_daemon_does_not_run() {
    // The daemon of this case loads each worker's job into the account's own launchd on a Mac,
    // unless the run asked for that: begin with the stand-down.
    if kr_ipc::testing::account_launchd::stands_down("the daemon start") {
        return;
    }
    let mut world = World::new();
    let controller = world.host.store.stable(Program::Controller);
    let search = world.tools.folder.clone();
    // A hook of the person's own is in the agent's settings before anything is installed.
    let settings = world.home.join(".claude/settings.json");
    let own = "{\n  \"hooks\": {\n    \"Stop\": [\n      {\"hooks\": [{\"type\": \"command\", \"command\": \"their-hook\"}]}\n    ]\n  }\n}\n";
    std::fs::create_dir_all(settings.parent().expect("the agent's folder"))
        .expect("the agent's folder");
    std::fs::write(&settings, own).expect("the person's settings");
    world
        .host
        .start_daemon_with(&controller, &[("PATH", search.as_os_str())], &[])
        .await;
    let installed = world.run(
        &world.installed_kr(),
        &[
            "skill",
            "install",
            "--agent",
            "claude-code",
            "--scope",
            "user",
        ],
    );
    assert!(installed.status.success(), "{}", text(&installed));
    let written = std::fs::read_to_string(&settings).expect("the settings");
    assert!(
        written.contains("agent hook") && written.contains("their-hook"),
        "the installation wrote its hook element beside the person's: {written}"
    );

    // Without --yes the command lists the step, for the agent whose record stands.
    let plan = world.run(&world.installed_kr(), &["host", "uninstall"]);
    assert!(plan.status.success(), "{}", text(&plan));
    assert!(
        text(&plan).contains("agents' hook entries: what kr installed for claude-code"),
        "{}",
        text(&plan)
    );

    // No daemon runs: the step stays as it was, says the command, and the run goes on.
    assert!(
        world.host.stop_the_daemon().await,
        "the case's daemon stopped"
    );
    let refused = world.run(&world.installed_kr(), &["host", "uninstall", "--yes"]);
    assert!(!refused.status.success(), "{}", text(&refused));
    assert!(
        text(&refused).contains("kr skill remove --agent claude-code --scope user"),
        "{}",
        text(&refused)
    );
    assert_eq!(
        std::fs::read_to_string(&settings).expect("the settings"),
        written,
        "the settings are as they were"
    );

    // The daemon runs again: the same command takes the entries out and leaves the person's.
    world
        .host
        .start_daemon_with(&controller, &[("PATH", search.as_os_str())], &[])
        .await;
    let removed = world.run(&world.installed_kr(), &["host", "uninstall", "--yes"]);
    assert!(removed.status.success(), "{}", text(&removed));
    let left = std::fs::read_to_string(&settings).expect("the settings");
    assert!(
        left.contains("their-hook") && !left.contains("agent hook"),
        "only the person's hook is left: {left}"
    );
    assert!(
        !world.home.join(".claude/skills/kalareach-contact").exists(),
        "the skill goes with its record"
    );
}

/// lingering is only offered, and only where setup's record says that setup turned it on. With no
/// record the question is not asked and nothing is called; with the record, no answer and a no
/// leave lingering on and the record in place, and a yes turns it off through the login
/// manager's own command once and takes the record away.
#[cfg(target_os = "linux")]
#[test]
fn lingering_is_offered_only_where_setup_turned_it_on_and_never_taken_without_a_yes() {
    let control = World::new();
    let (unasked, _) = control.on_a_terminal(
        &World::loose_kr(),
        &["host", "uninstall", "--yes"],
        "",
        Some("y\n"),
    );
    assert!(
        !unasked.contains("Turn it off now"),
        "no record, no question: {unasked}"
    );
    assert_eq!(
        control.tools.calls(),
        Vec::<String>::new(),
        "nothing was called where no record says that setup turned lingering on"
    );

    let world = World::new();
    let enabled = world.run(&World::loose_kr(), &["host", "linger", "--enable"]);
    assert!(enabled.status.success(), "{}", text(&enabled));
    let record = world.state_root().join(kr_cli::linger::MARKER_FILE);
    assert!(record.is_file(), "the record that setup turned it on");
    assert_eq!(world.tools.lingering(), "yes");

    let uninstall = ["host", "uninstall", "--yes"];
    let (declined, done) = world.on_a_terminal(&World::loose_kr(), &uninstall, "", Some("n\n"));
    assert!(done, "{declined}");
    assert!(declined.contains("Turn it off now"), "{declined}");
    assert_eq!(world.tools.called("disable-linger"), 0);
    assert_eq!(world.tools.lingering(), "yes", "lingering stays on");
    assert!(record.is_file(), "the record stays");

    // A line typed before the question is not its answer.
    let (ahead, done) = world.on_a_terminal(&World::loose_kr(), &uninstall, "y\n", Some("n\n"));
    assert!(done, "{ahead}");
    assert_eq!(
        world.tools.called("disable-linger"),
        0,
        "what was typed before the question is discarded: {ahead}"
    );

    // An answer that does not come from a terminal is no answer, and under --json none is asked.
    let piped = world.run_answering(&World::loose_kr(), &uninstall, "y\n");
    assert!(piped.status.success(), "{}", text(&piped));
    let json = world.run_answering(
        &World::loose_kr(),
        &["--json", "host", "uninstall", "--yes"],
        "y\n",
    );
    assert!(json.status.success(), "{}", text(&json));
    assert_eq!(
        world.tools.called("disable-linger"),
        0,
        "no terminal, no answer"
    );
    assert!(
        !String::from_utf8_lossy(&json.stdout).contains("Turn it off now"),
        "nothing but documents goes to standard output"
    );

    let (accepted, done) = world.on_a_terminal(&World::loose_kr(), &uninstall, "", Some("y\n"));
    assert!(done, "{accepted}");
    assert_eq!(world.tools.called("disable-linger"), 1);
    assert_eq!(world.tools.lingering(), "no", "lingering is off");
    assert!(!record.exists(), "the record is taken away with it");
}

/// the data that stays is listed with one removal line for each item and nothing is deleted, with
/// or without `--json`: this host's state and runtime folders and the files of its state root, the
/// key store's two commands with their caution; an environment that the store does not record is
/// not listed. The lines are printed for folders that the host's own roots hold.
#[test]
fn the_data_is_listed_with_a_removal_line_for_each_item_and_nothing_is_deleted() {
    let world = World::new();
    let paths = world.host.tree.paths();
    let id = paths
        .open_environment_id()
        .expect("an environment identity");
    let environment = paths.environment(id);
    let (state, runtime) = (
        environment.state_dir().to_path_buf(),
        environment.runtime_dir().to_path_buf(),
    );
    std::fs::create_dir_all(state.join("secrets")).expect("a folder of keys");
    std::fs::write(state.join("secrets").join("item"), "a key").expect("a key file");
    std::fs::write(state.join("pairing"), "a pairing").expect("a data file");
    std::fs::create_dir_all(&runtime).expect("the runtime folder");
    std::fs::write(runtime.join("socket-record"), "runtime").expect("a runtime file");
    let identity = paths.environment_id_file();
    assert!(identity.is_file(), "the environment's identity file");
    // What this host does not own: a folder of an environment that the store does not record.
    let other = world.state_root().join("environments").join("not-served");
    std::fs::create_dir_all(&other).expect("another environment's folder");
    std::fs::write(other.join("data"), "stays").expect("its file");

    let shown = world.run(&World::loose_kr(), &["host", "uninstall", "--yes"]);
    assert!(shown.status.success(), "{}", text(&shown));
    let said = text(&shown);
    for path in [&state, &runtime, &identity] {
        assert!(
            said.contains(&format!("rm -rf -- '{}'", path.display())),
            "a removal line for {}: {said}",
            path.display()
        );
        assert!(path.exists(), "{} stays", path.display());
    }
    assert!(state.join("pairing").is_file(), "the data stays");
    assert!(runtime.join("socket-record").is_file());
    assert!(other.join("data").is_file());
    assert!(!said.contains("not-served"), "{said}");
    assert!(
        said.contains("security delete-generic-password -s KalaReach")
            && said.contains("secret-tool clear service KalaReach")
            && said.contains("Caution"),
        "the key store's commands and their caution: {said}"
    );

    let data = world.run(
        &World::loose_kr(),
        &["--json", "host", "uninstall", "--yes"],
    );
    assert!(data.status.success(), "{}", text(&data));
    let documents: Vec<Value> = serde_json::Deserializer::from_slice(&data.stdout)
        .into_iter::<Value>()
        .map(|document| document.expect("standard output holds documents only"))
        .collect();
    let remains = documents
        .iter()
        .find(|document| document["step"] == "remains")
        .expect("the document of what remains");
    let items = remains["data"]["items"].as_array().expect("the items");
    let line_of = |path: &Path| {
        items
            .iter()
            .find(|item| item["path"] == path.display().to_string())
            .map(|item| item["command"].clone())
    };
    assert_eq!(
        line_of(&state),
        Some(Value::from(format!("rm -rf -- '{}'", state.display())))
    );
    assert!(state.join("pairing").is_file(), "the data stays");
}
