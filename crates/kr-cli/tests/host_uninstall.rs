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

use kr_cli::uninstall::{Remover, refusal};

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
            "{{\"version\":1,\"steps\":{{}},\"path_file\":{}}}",
            serde_json::to_string(&profile.display().to_string()).expect("a path as text")
        );
        std::fs::write(self.state_root().join("setup.json"), record).expect("the record");
    }
}

/// The block that setup appends, written the way `kr setup` writes it.
const BLOCK: &str = "# >>> kalareach: kr on the search path >>>\nexport PATH=\"/somewhere/bin:$PATH\"\n# <<< kalareach: kr on the search path <<<\n";

/// the removers run in the order the design gives: the sessions, the login item and
/// the service definition while the daemon runs, lingering, the daemon, the shell entry, the search
/// path block, the terminal profile and the store.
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
            "login item",
            "service definition",
            "lingering",
            "control daemon",
            "shell entry",
            "search path block",
            "terminal profile",
            "state folders",
            "release store",
        ]
    );
}

/// root is refused, and a user is not.
#[test]
fn root_is_refused_before_anything_is_read() {
    assert!(refusal(true).is_some(), "root is refused");
    assert!(refusal(false).is_none(), "a user is not");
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

/// a full run removes the store through a copy outside it, keeps the person's data,
/// says where it is, and leaves no copy behind; a second run finds nothing to do and says so.
#[test]
fn a_full_run_removes_the_store_by_a_copy_and_keeps_the_data() {
    let world = World::new();
    std::fs::create_dir_all(world.state_root()).expect("the state root");
    std::fs::write(world.state_root().join("pairings.keep"), "kept").expect("a data file");
    let removed = world.run(&world.installed_kr(), &["host", "uninstall", "--yes"]);
    assert!(removed.status.success(), "{}", text(&removed));
    assert!(
        !world.host.store.root().exists(),
        "the store is gone: {}",
        text(&removed)
    );
    assert!(
        world.state_root().join("pairings.keep").is_file(),
        "the person's data stays"
    );
    assert!(
        text(&removed).contains("Your data stays in"),
        "{}",
        text(&removed)
    );
    let copies = std::fs::read_dir(world.temporary())
        .expect("the temporary folder")
        .flatten()
        .count();
    assert_eq!(copies, 0, "the copy removed its own file and folder");

    let again = world.run(&World::loose_kr(), &["host", "uninstall", "--yes"]);
    assert!(again.status.success(), "{}", text(&again));
    assert!(
        text(&again).contains("finds nothing to do"),
        "{}",
        text(&again)
    );
}

/// a release that another process holds stays, is named, and the command fails; the
/// other release goes. The holder is the case's own lock on the release's manifest.
#[test]
fn a_release_that_another_process_holds_stays_and_is_named() {
    let world = World::new();
    let second = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    world.host.put(&second);
    let manifest = std::fs::File::open(world.host.store.manifest(second.name())).expect("opens");
    rustix::fs::flock(&manifest, rustix::fs::FlockOperation::NonBlockingLockShared)
        .expect("the case holds the release");
    let removed = world.run(&world.installed_kr(), &["host", "uninstall", "--yes"]);
    assert!(
        !removed.status.success(),
        "a release stays: {}",
        text(&removed)
    );
    assert!(
        text(&removed).contains(second.name().as_str()),
        "the release that stays is named: {}",
        text(&removed)
    );
    assert!(world.host.store.release_directory(second.name()).is_dir());
    assert!(
        !world
            .host
            .store
            .release_directory(world.first.name())
            .exists(),
        "the release nothing held is gone"
    );
    assert!(world.host.store.is_store(), "the store stays whole");
    drop(manifest);
}

/// a folder for the copy that cannot be made says so, removes nothing of the store,
/// and a second run finishes the removal.
#[test]
fn a_second_run_finishes_what_a_run_that_could_not_hand_over_left() {
    let world = World::new();
    let mut command = world.command(&world.installed_kr(), &["host", "uninstall", "--yes"]);
    command.env("TMPDIR", world.host.tree.root().join("no-such-folder"));
    let first = finish_within(command.spawn().expect("starts"), Duration::from_secs(300));
    assert!(!first.status.success(), "{}", text(&first));
    assert!(
        world.host.store.is_store(),
        "the store is whole: {}",
        text(&first)
    );
    assert!(
        world
            .host
            .store
            .release_directory(world.first.name())
            .is_dir()
    );
    let second = world.run(&world.installed_kr(), &["host", "uninstall", "--yes"]);
    assert!(second.status.success(), "{}", text(&second));
    assert!(!world.host.store.root().exists(), "{}", text(&second));
}

/// the search path block goes and every other line of the profile stays.
#[test]
fn the_search_path_block_goes_and_every_other_line_stays() {
    let world = World::new();
    let profile = world.home.join(".profile");
    let others = "alias ll='ls -l'\nexport EDITOR=vi\n";
    std::fs::write(&profile, format!("{others}\n{BLOCK}")).expect("the profile");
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
    std::fs::write(&outside, format!("export A=1\n\n{BLOCK}")).expect("a file outside");
    let link = world.home.join(".profile");
    std::os::unix::fs::symlink(&outside, &link).expect("a link");
    world.setup_record_names(&link);
    let refused = world.run(&World::loose_kr(), &["host", "uninstall", "--yes"]);
    assert!(!refused.status.success(), "{}", text(&refused));
    assert_eq!(
        std::fs::read_to_string(&outside).expect("reads"),
        format!("export A=1\n\n{BLOCK}"),
        "the file the link leads to is as it was"
    );
    assert!(text(&refused).contains("real-profile") || text(&refused).contains(".profile"));
    // A record that names a file outside the home folder outright.
    world.setup_record_names(&outside);
    let named = world.run(&World::loose_kr(), &["host", "uninstall", "--yes"]);
    assert!(!named.status.success(), "{}", text(&named));
    assert_eq!(
        std::fs::read_to_string(&outside).expect("reads"),
        format!("export A=1\n\n{BLOCK}")
    );
}

/// a session list that cannot be read stops the command before anything is removed.
#[test]
fn an_unreadable_session_inventory_stops_the_removal() {
    use std::os::unix::fs::PermissionsExt as _;
    let world = World::new();
    let profile = world.home.join(".profile");
    std::fs::write(&profile, BLOCK).expect("the profile");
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
        BLOCK,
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
        !world.host.store.root().exists(),
        "the store is gone: {}",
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

/// lingering is only offered, and only where setup's record says that setup turned it on. With no
/// record the question is not asked and nothing is called; with the record, no answer and a no
/// leave lingering on and the record in place, and a yes turns it off through the login
/// manager's own command once and takes the record away.
#[cfg(target_os = "linux")]
#[test]
fn lingering_is_offered_only_where_setup_turned_it_on_and_never_taken_without_a_yes() {
    let control = World::new();
    let unasked = control.run_answering(&World::loose_kr(), &["host", "uninstall", "--yes"], "y\n");
    assert!(unasked.status.success(), "{}", text(&unasked));
    assert!(
        !text(&unasked).contains("Turn it off now"),
        "{}",
        text(&unasked)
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

    let declined = world.run_answering(&World::loose_kr(), &["host", "uninstall", "--yes"], "n\n");
    assert!(declined.status.success(), "{}", text(&declined));
    assert!(
        text(&declined).contains("Turn it off now"),
        "{}",
        text(&declined)
    );
    assert_eq!(world.tools.called("disable-linger"), 0);
    assert_eq!(world.tools.lingering(), "yes", "lingering stays on");
    assert!(record.is_file(), "the record stays");

    let unanswered = world.run(&World::loose_kr(), &["host", "uninstall", "--yes"]);
    assert!(unanswered.status.success(), "{}", text(&unanswered));
    assert_eq!(world.tools.called("disable-linger"), 0, "no answer is a no");

    let accepted = world.run_answering(&World::loose_kr(), &["host", "uninstall", "--yes"], "y\n");
    assert!(accepted.status.success(), "{}", text(&accepted));
    assert_eq!(world.tools.called("disable-linger"), 1);
    assert_eq!(world.tools.lingering(), "no", "lingering is off");
    assert!(!record.exists(), "the record is taken away with it");
}

/// What `kr host uninstall` says when the call that replaces the process fails with `error`, the
/// path of the copy it was to start, and the temporary folder the copy was made in. The case gives
/// the one call that replaces the process: no real refusal by a folder is made.
fn handed_over_failing_with(
    world: &World,
    error: std::io::ErrorKind,
) -> (String, PathBuf, PathBuf) {
    let image = world.host.scratch("image").join("kr");
    std::fs::write(&image, b"the bytes of a program").expect("a stand-in for the program");
    let temporary = world.temporary();
    let mut copy = None;
    let said =
        kr_cli::uninstall::hand_over(&world.host.store, &[], &image, &temporary, &mut |command| {
            copy = Some(PathBuf::from(command.get_program()));
            std::io::Error::from(error)
        });
    (
        kr_client::Said::said(&said).to_string(),
        copy.expect("the copy was to be started"),
        temporary,
    )
}

/// a person's data stays without `--purge` and its typed word; with both, exactly the folders that
/// are listed go and nothing else, and the key store is said to be left alone.
#[tokio::test(flavor = "multi_thread")]
async fn purge_deletes_exactly_the_listed_folders_and_only_on_the_typed_word() {
    use std::os::unix::fs::DirBuilderExt as _;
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
    // The command names a folder by its path, which holds the environment's short name.
    let named = state
        .file_name()
        .expect("the state folder's name")
        .to_string_lossy()
        .into_owned();
    std::fs::create_dir_all(environment.descriptors_dir()).expect("the descriptors folder");
    std::fs::create_dir_all(state.join("secrets")).expect("a folder of keys");
    std::fs::write(state.join("secrets").join("item"), "a key").expect("a key file");
    std::fs::write(state.join("pairing"), "a pairing").expect("a data file");
    std::fs::create_dir_all(&runtime).expect("the runtime folder");
    std::fs::write(runtime.join("socket-record"), "runtime").expect("a runtime file");
    // What no environment of this host owns: a file in the state root, and the folder of an
    // environment that this host does not serve.
    let unlisted_file = world.state_root().join("unlisted");
    std::fs::write(&unlisted_file, "stays").expect("a file in the state root");
    let other = world.state_root().join("environments").join("not-served");
    std::fs::create_dir_all(&other).expect("another environment's folder");
    std::fs::write(other.join("data"), "stays").expect("its file");
    // No daemon serves this host, and the case shows it before any folder goes: the harness's own
    // check takes the host's lock, which lies in the state folder.
    assert!(
        stop_daemon_of(&world.host.tree).await,
        "no daemon serves the host before the folders go"
    );

    let plan = world.run(&World::loose_kr(), &["host", "uninstall", "--purge"]);
    assert!(plan.status.success(), "{}", text(&plan));
    assert!(text(&plan).contains(&named), "{}", text(&plan));
    assert!(state.join("pairing").is_file(), "a plan changes nothing");

    let without = world.run(&World::loose_kr(), &["host", "uninstall", "--yes"]);
    assert!(without.status.success(), "{}", text(&without));
    assert!(state.join("pairing").is_file(), "no --purge, no deletion");
    assert!(runtime.join("socket-record").is_file());

    let wrong = world.run_answering(
        &World::loose_kr(),
        &["host", "uninstall", "--yes", "--purge"],
        "no\n",
    );
    assert!(wrong.status.success(), "{}", text(&wrong));
    assert!(
        text(&wrong).contains(&named),
        "the folders are listed before the word: {}",
        text(&wrong)
    );
    assert!(state.join("pairing").is_file(), "another word keeps them");
    assert!(runtime.join("socket-record").is_file());

    let typed = world.run_answering(
        &World::loose_kr(),
        &["host", "uninstall", "--yes", "--purge"],
        "purge\n",
    );
    assert!(typed.status.success(), "{}", text(&typed));
    assert!(
        !state.exists(),
        "the state folder is deleted: {}",
        text(&typed)
    );
    assert!(!runtime.exists(), "the runtime folder is deleted");
    assert!(unlisted_file.is_file(), "a file that was not listed stays");
    assert!(
        other.join("data").is_file(),
        "an environment not listed stays"
    );
    assert!(
        text(&typed).contains(kr_ipc::verify::CONTROLLER_SECRET_SERVICE)
            && text(&typed).contains("key store"),
        "the key store is said to be left alone: {}",
        text(&typed)
    );
    // The harness's teardown takes the host's lock, in the state folder, to establish that no
    // daemon serves the host: put an empty folder back where it looks.
    for folder in [&state, &runtime] {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(folder)
            .expect("a folder put back");
    }
}

/// a copy that a folder will not run is said so, the cure is named, the copy and its folder are
/// removed, and the store is whole.
#[test]
fn a_copy_that_a_folder_refuses_to_run_is_said_and_the_store_stays_whole() {
    let world = World::new();
    let (said, copy, temporary) =
        handed_over_failing_with(&world, std::io::ErrorKind::PermissionDenied);
    assert!(said.contains("forbids running programs"), "{said}");
    assert!(said.contains("TMPDIR"), "{said}");
    assert!(!copy.exists(), "the copy is removed");
    assert!(
        !copy.parent().expect("the copy's folder").exists(),
        "and so is its folder"
    );
    assert_eq!(
        std::fs::read_dir(&temporary).expect("reads").count(),
        0,
        "nothing is left in the temporary folder"
    );
    assert!(world.host.store.is_store(), "the store is whole");
    assert!(
        world
            .host
            .store
            .release_directory(world.first.name())
            .is_dir()
    );
}

/// a copy that fails to start for another reason names no cure that does not apply, and the
/// store is whole.
#[test]
fn a_copy_that_fails_to_start_for_another_reason_names_no_wrong_cure() {
    let world = World::new();
    let (said, copy, _) = handed_over_failing_with(&world, std::io::ErrorKind::NotFound);
    assert!(!said.contains("forbids running programs"), "{said}");
    assert!(!said.contains("TMPDIR"), "{said}");
    assert!(said.contains("second run finishes the store"), "{said}");
    assert!(!copy.exists(), "the copy is removed");
    assert!(world.host.store.is_store(), "the store is whole");
}
