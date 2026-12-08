//! The release a package manager puts on a host is admitted to the host's store by the first
//! command of its `kr`, and the command runs as the store's own copy.
//!
//! A package manager keeps the release unpacked under a prefix of its own (`Cellar` or `Caskroom`
//! for Homebrew). Each release here is assembled from the programs this workspace built, signed
//! with a channel root this process makes, and written under such a prefix inside a host tree of the
//! test's own, whose home directory names the store as a default install does.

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

/// A host tree whose home directory names the store: where `kr` looks for it when nothing says.
struct Home {
    host: Host,
    home: PathBuf,
    store: Store,
}

impl Home {
    fn new() -> Self {
        let host = Host::bare();
        let home = host.scratch("home");
        let root = if cfg!(target_os = "macos") {
            home.join("Library/Application Support/KalaReach/host")
        } else {
            home.join(".local/share/kalareach/host")
        };
        Self {
            store: Store::at(root),
            host,
            home,
        }
    }

    /// Writes a release under a package manager's prefix, and returns its `kr`.
    fn prefix(&self, manager_directory: &str, release: &Assembled) -> PathBuf {
        let tree = self
            .host
            .scratch(manager_directory)
            .join("kalareach")
            .join(release.name().as_str())
            .join("libexec");
        release.write(&tree);
        start_each_once(&tree);
        tree
    }

    fn command(&self, program: &Path, arguments: &[&str]) -> Command {
        let mut command = self.host.command(program, arguments);
        command
            .env("HOME", &self.home)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    fn run(&self, program: &Path, arguments: &[&str]) -> Output {
        let child = self
            .command(program, arguments)
            .spawn()
            .unwrap_or_else(|error| panic!("{} did not start: {error}", program.display()));
        finish_within(child, Duration::from_secs(300))
    }

    /// Runs a program with standard error on the device that has no room for anything written to it.
    #[cfg(target_os = "linux")]
    fn run_on_a_full_stream(&self, program: &Path, arguments: &[&str]) -> Output {
        let mut command = self.command(program, arguments);
        command.stderr(Stdio::from(
            std::fs::OpenOptions::new()
                .write(true)
                .open("/dev/full")
                .expect("opens the device that has no room"),
        ));
        let child = command
            .spawn()
            .unwrap_or_else(|error| panic!("{} did not start: {error}", program.display()));
        finish_within(child, Duration::from_secs(300))
    }

    /// Runs a program as a person's own shell does: under the umask 022 that most systems start a
    /// login with, with this home, a temporary directory of its own and nothing that names the
    /// runtime or the state root, so that both are the defaults of this home.
    fn run_as_a_person(&self, program: &Path, arguments: &[&str]) -> Output {
        let temporary = self.home.join("tmp");
        std::fs::create_dir_all(&temporary).expect("a temporary directory");
        let child = Command::new("/bin/sh")
            .args(["-c", "umask 022 && exec \"$0\" \"$@\""])
            .arg(program)
            .args(arguments)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.home)
            .env("TMPDIR", &temporary)
            .current_dir(&self.home)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|error| panic!("{} did not start: {error}", program.display()));
        finish_within(child, Duration::from_secs(300))
    }

    /// `kr host versions`, which answers only for a `kr` of a store.
    fn versions(&self, program: &Path) -> (Output, Value) {
        let output = self.run(program, &["--json", "host", "versions"]);
        let said = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
        (output, said)
    }

    /// A command that reads nothing of the host and recovers nothing, so a package manager's `kr`
    /// admits its release before it runs: what the first command of a person's day is. What it
    /// printed is the runtime and state roots, when it ran.
    fn first_command(&self, program: &Path) -> (Output, Value) {
        let output = self.run(program, &["--json", "host", "paths"]);
        let said = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
        (output, said)
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        // An installed release is read-only, and the tree goes whole: its directories are opened
        // to removal first.
        writable(self.store.root());
    }
}

fn kr(tree: &Path) -> PathBuf {
    tree.join("bin").join(Program::Kr.file_name())
}

/// What a command said, on standard error and, in `--json` mode, in the failure it printed.
fn said(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    )
}

/// KR-REQ-26.03: the first command of a package manager's `kr` puts its release into the store and
/// makes it current, runs as the store's copy, and records the package manager; a `kr` that no
/// package manager put where it is does none of it, which is the control.
#[test]
fn the_first_command_of_a_package_managers_kr_admits_its_release() {
    let home = Home::new();
    let one = Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1);

    // The control: an unpacked release that no package manager keeps is not admitted by running it.
    let unpacked = home.prefix("unpacked", &one);
    let (control, _) = home.versions(&kr(&unpacked));
    assert!(
        !control.status.success(),
        "an unpacked release is not a store's"
    );
    assert!(
        said(&control).contains("not of an installed release"),
        "{}",
        said(&control)
    );
    assert!(!home.store.is_store(), "nothing was admitted");

    let tree = home.prefix("Cellar", &one);
    let (admitted, shown) = home.first_command(&kr(&tree));
    assert!(admitted.status.success(), "{}", said(&admitted));
    assert!(
        shown.get("state_root").is_some(),
        "the command ran: {shown}"
    );
    assert_eq!(
        home.store.current().expect("reads"),
        Some(one.name().clone())
    );
    assert_eq!(
        kr_cli::update::installer(&home.store)
            .expect("reads")
            .as_deref(),
        Some("homebrew")
    );
    // `host versions` answers only for a kr of a store.
    let (_, listed) = home.versions(&home.store.stable(Program::Kr));
    assert_eq!(listed["releases"][0]["current"], true);

    // The prefix is the package manager's, and its removal leaves the host as it is.
    std::fs::remove_dir_all(home.host.scratch("Cellar")).expect("the prefix goes");
    let (after, listed) = home.versions(&home.store.stable(Program::Kr));
    assert!(after.status.success(), "{}", said(&after));
    assert_eq!(listed["releases"][0]["release"], one.name().as_str());
    assert!(
        home.store
            .release_directory(one.name())
            .join("bin/kr")
            .is_file()
    );
}

/// KR-REQ-26.03: a release that is not what its signed manifest says is refused with its reason, and
/// the command does not run.
#[test]
fn a_tree_that_cannot_be_checked_is_not_admitted_and_the_command_does_not_run() {
    let home = Home::new();
    let one = Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1);
    let tree = home.prefix("Cellar", &one);
    std::fs::write(tree.join(module_tree()[0].0), "# something else\n").expect("changed");

    let (refused, shown) = home.first_command(&kr(&tree));
    assert!(!refused.status.success());
    assert!(
        said(&refused).contains("is not what its manifest says"),
        "{}",
        said(&refused)
    );
    assert_eq!(shown["ok"], false, "{shown}");
    assert!(shown.get("state_root").is_none(), "the command did not run");
    assert_eq!(home.store.current().ok().flatten(), None);
}

/// KR-REQ-26.03: a package manager's upgrade leaves the release before it in `versions/`, and the
/// new release is current from its first command.
#[test]
fn an_upgrade_by_a_package_manager_leaves_the_release_before_it_in_the_store() {
    let home = Home::new();
    let one = Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1);
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let first = home.prefix("Cellar", &one);
    assert!(home.first_command(&kr(&first)).0.status.success());

    let second = home.prefix("Cellar", &two);
    // The upgrade removes the old keg, as Homebrew does, before the new release runs.
    std::fs::remove_dir_all(first.parent().expect("a keg")).expect("the old keg goes");
    let (upgraded, _) = home.first_command(&kr(&second));
    assert!(upgraded.status.success(), "{}", said(&upgraded));
    let (_, listed) = home.versions(&home.store.stable(Program::Kr));
    assert_eq!(
        home.store.current().expect("reads"),
        Some(two.name().clone())
    );
    assert!(
        home.store
            .release_directory(one.name())
            .join("bin/kr")
            .is_file(),
        "the release before it is kept"
    );
    let names: Vec<&str> = listed["releases"]
        .as_array()
        .expect("releases")
        .iter()
        .filter_map(|kept| kept["release"].as_str())
        .collect();
    assert!(names.contains(&one.name().as_str()) && names.contains(&two.name().as_str()));
    assert_eq!(
        kr_cli::update::installer(&home.store)
            .expect("reads")
            .as_deref(),
        Some("homebrew")
    );
}

/// KR-REQ-26.03: an update that waits leaves the release that is current in place and does not stop
/// the command, which runs as that release.
#[test]
fn an_update_that_waits_does_not_stop_the_command() {
    let home = Home::new();
    let one = Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1);
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let first = home.prefix("Cellar", &one);
    assert!(home.first_command(&kr(&first)).0.status.success());

    // Another update of the host is under way: it holds the update lock.
    let busy = home
        .store
        .try_lock_update()
        .expect("the lock")
        .expect("free");
    let second = home.prefix("Cellar", &two);
    let (waited, shown) = home.first_command(&kr(&second));
    assert!(waited.status.success(), "{}", said(&waited));
    assert!(
        said(&waited).contains("another update of this host is running"),
        "{}",
        said(&waited)
    );
    assert!(
        shown.get("state_root").is_some(),
        "the command ran: {shown}"
    );
    drop(busy);
    assert_eq!(
        home.store.current().expect("reads"),
        Some(one.name().clone())
    );
}

/// KR-REQ-27.05, full disks: the reason an update waits is lost when standard error refuses it, and
/// the command goes on. The release in the prefix is newer, so the current release's `kr` is asked
/// to take it in as an update, with a null standard output and the standard error the command was
/// given, and another update holds the lock. That `kr` writes why it waits on that standard error
/// and ends 9, which the command takes for a wait. The case reads the end of the command: with the
/// line refused it ends 0, as it does with room, with the same standard output, and the current
/// release is unchanged. The command goes on only after an update that ends 0 or 9, so the case
/// reads the update's own status no further than that. The reason is lost as any line that
/// standard error refuses is.
#[cfg(target_os = "linux")]
#[test]
fn a_wait_standard_error_refuses_is_lost_and_the_command_still_runs_as_the_stores_kr() {
    let home = Home::new();
    let one = Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1);
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let first = home.prefix("Cellar", &one);
    assert!(home.first_command(&kr(&first)).0.status.success());

    // Another update of the host is under way: it holds the update lock.
    let busy = home
        .store
        .try_lock_update()
        .expect("the lock")
        .expect("free");
    let second = home.prefix("Cellar", &two);

    // The control: with room, the reason is said and the command runs as the current release,
    // printing the roots it was asked for.
    let control = home.run(&kr(&second), &["host", "paths"]);
    assert!(control.status.success(), "{}", said(&control));
    assert!(
        String::from_utf8_lossy(&control.stderr).contains("another update of this host is running"),
        "{}",
        said(&control)
    );
    assert!(
        !control.stdout.is_empty(),
        "the command ran: {}",
        said(&control)
    );

    let refused = home.run_on_a_full_stream(&kr(&second), &["host", "paths"]);
    assert_eq!(
        refused.status.code(),
        Some(0),
        "the lost reason does not end the command: {}",
        said(&refused)
    );
    assert_eq!(
        String::from_utf8_lossy(&refused.stdout),
        String::from_utf8_lossy(&control.stdout),
        "the command printed the roots it was asked for"
    );
    drop(busy);
    assert_eq!(
        home.store.current().expect("reads"),
        Some(one.name().clone()),
        "the wait left the current release in place"
    );
}

/// KR-REQ-26.03: two first commands at once admit the release once, and both run.
#[test]
fn two_first_commands_at_once_admit_one_release() {
    let home = Home::new();
    let one = Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1);
    let tree = home.prefix("Cellar", &one);
    let children: Vec<_> = (0..2)
        .map(|_| {
            home.command(&kr(&tree), &["--json", "host", "paths"])
                .spawn()
                .expect("kr starts")
        })
        .collect();
    for child in children {
        let output = finish_within(child, Duration::from_secs(300));
        assert!(output.status.success(), "{}", said(&output));
    }
    assert_eq!(
        home.store.current().expect("reads"),
        Some(one.name().clone())
    );
    assert_eq!(home.store.releases().expect("reads").len(), 1);
}

/// KR-REQ-26.03: a release that carries no update channel root is refused, and the command does not
/// run: nothing could check what the package manager's release says it is. The first test is the
/// control, a release with its root.
#[test]
fn a_release_with_no_channel_root_is_not_admitted_and_the_command_does_not_run() {
    let home = Home::new();
    let one = Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1);
    let tree = home.prefix("Cellar", &one);
    // A release whose manifest lists no root and whose files are all there: nothing but the root's
    // absence is wrong with it, and a first installation by hand takes it without a signature check.
    std::fs::remove_file(tree.join(kr_cli::update::release::CHANNEL_ROOT)).expect("removed");
    let path = tree.join("release.json");
    let mut document: Value =
        serde_json::from_slice(&std::fs::read(&path).expect("the manifest")).expect("JSON");
    let files = document["signed"]["files"].as_array_mut().expect("files");
    files.retain(|file| file["path"] != kr_cli::update::release::CHANNEL_ROOT);
    std::fs::write(&path, document.to_string()).expect("written");

    let (refused, shown) = home.first_command(&kr(&tree));
    assert!(!refused.status.success(), "{}", said(&refused));
    assert!(
        said(&refused).contains("update channel root"),
        "{}",
        said(&refused)
    );
    assert!(shown.get("state_root").is_none(), "the command did not run");
    assert!(!home.store.is_store(), "nothing was admitted");
}

/// KR-REQ-26.03: a package manager's prefix that has lost its manifest is refused, and is never
/// taken for a build of this checkout that runs from where it is.
#[test]
fn a_package_managers_release_without_its_manifest_is_refused() {
    let home = Home::new();
    let one = Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1);
    let tree = home.prefix("Cellar", &one);
    std::fs::remove_file(tree.join("release.json")).expect("removed");

    let (refused, shown) = home.first_command(&kr(&tree));
    assert!(!refused.status.success());
    assert!(said(&refused).contains("no manifest"), "{}", said(&refused));
    assert_eq!(shown["ok"], false, "{shown}");
    assert!(shown.get("state_root").is_none(), "the command did not run");
    assert!(!home.store.is_store(), "nothing was admitted");
}

/// The words a program was started with, as the kernel records them.
#[cfg(target_os = "linux")]
fn words_of(pid: u32) -> Vec<String> {
    std::fs::read(format!("/proc/{pid}/cmdline"))
        .map(|bytes| {
            bytes
                .split(|byte| *byte == 0)
                .filter(|word| !word.is_empty())
                .map(|word| String::from_utf8_lossy(word).into_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// The programs `parent` started and still has.
#[cfg(target_os = "linux")]
fn children_of(parent: u32) -> Vec<u32> {
    let Ok(processes) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    processes
        .flatten()
        .filter_map(|process| {
            let pid: u32 = process.file_name().to_str()?.parse().ok()?;
            let stat = std::fs::read_to_string(process.path().join("stat")).ok()?;
            // `pid (name) state parent ...`: the name may hold spaces and brackets, so the fields
            // are those after the last bracket.
            let after = stat.rsplit_once(')')?.1;
            let started_by: u32 = after.split_whitespace().nth(1)?.parse().ok()?;
            (started_by == parent).then_some(pid)
        })
        .collect()
}

/// Asks until it answers. The wait is for a state of the program the case started, and ends the
/// case with `what` when the program never gets there; it measures nothing.
#[cfg(target_os = "linux")]
fn until<T>(what: &str, mut ask: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        if let Some(found) = ask() {
            return found;
        }
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A program the case started and must not leave behind: ended, by the file its stand-in waits for
/// and then by its process number, when the case leaves.
#[cfg(target_os = "linux")]
struct Started {
    child: std::process::Child,
    end: PathBuf,
}

#[cfg(target_os = "linux")]
impl Drop for Started {
    fn drop(&mut self) {
        let _ = std::fs::write(&self.end, b"");
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Makes the `kr` the store keeps for `release` a program that stays alive until the file `end`
/// exists, as a command that takes its time does, so that a case can read how it was started.
#[cfg(target_os = "linux")]
fn make_the_stores_kr_wait(home: &Home, release: &Assembled, end: &Path) {
    let directory = home.store.release_directory(release.name());
    writable(&directory);
    let program = home.store.release_program(release.name(), Program::Kr);
    std::fs::remove_file(&program).expect("the release's kr goes");
    kr_ipc::testing::place_script(
        &program,
        format!(
            "#!/bin/sh\nwhile [ ! -e '{}' ]; do sleep 1; done\n",
            end.display()
        ),
    );
}

/// KR-REQ-26.09: a package manager's `kr` hands its command to the `kr` of the release `current`
/// names by that release's own path, with no link in it. The command stays alive, so the case reads
/// the words it was started with: the shell that runs the stand-in's text is the first, and the
/// path the store's `kr` was started by is the second.
#[cfg(target_os = "linux")]
#[test]
fn a_package_managers_kr_hands_its_command_to_the_store_s_kr_by_the_release_s_own_path() {
    let home = Home::new();
    let one = Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1);
    let first = home.prefix("Cellar", &one);
    assert!(home.first_command(&kr(&first)).0.status.success());
    let end = home.host.scratch("ends").join("end");
    make_the_stores_kr_wait(&home, &one, &end);
    assert!(
        !home.store.held(one.name()).expect("asks"),
        "nothing holds the release before the command starts"
    );

    let started = Started {
        child: home
            .command(&kr(&first), &["host", "paths"])
            .spawn()
            .expect("the package manager's kr starts"),
        end,
    };
    let pid = started.child.id();
    let words = until("the command never became the store's kr", || {
        Some(words_of(pid)).filter(|words| words.first().map(String::as_str) == Some("/bin/sh"))
    });
    let path = PathBuf::from(&words[1]);
    assert_eq!(
        path,
        home.store.release_program(one.name(), Program::Kr),
        "the store's kr was started by the release's own path"
    );
    assert!(
        !path.starts_with(home.store.current_link()),
        "and not through the link"
    );
    // The stand-in holds nothing of its own, so the release is held by what the command handed on.
    assert!(
        home.store.held(one.name()).expect("asks"),
        "the store's kr starts already holding its release"
    );
}

/// KR-REQ-26.09: a package manager's `kr` that hands its release to the current release as an
/// update starts that release's `kr` by its own path, with no link in it. The update takes its
/// time, so the case reads the words the store's `kr` was started with.
#[cfg(target_os = "linux")]
#[test]
fn a_package_managers_kr_starts_the_current_release_s_kr_for_an_update_by_its_own_path() {
    let home = Home::new();
    let one = Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1);
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let first = home.prefix("Cellar", &one);
    assert!(home.first_command(&kr(&first)).0.status.success());
    let end = home.host.scratch("ends").join("end");
    make_the_stores_kr_wait(&home, &one, &end);

    assert!(
        !home.store.held(one.name()).expect("asks"),
        "nothing holds the release before the command starts"
    );
    let second = home.prefix("Cellar", &two);
    let mut started = Started {
        child: home
            .command(&kr(&second), &["host", "paths"])
            .spawn()
            .expect("the package manager's kr starts"),
        end: end.clone(),
    };
    let pid = started.child.id();
    let words = until(
        "the current release's kr was never started for the update",
        || {
            children_of(pid)
                .into_iter()
                .map(words_of)
                .find(|words| words.first().map(String::as_str) == Some("/bin/sh"))
        },
    );
    let path = PathBuf::from(&words[1]);
    assert_eq!(
        path,
        home.store.release_program(one.name(), Program::Kr),
        "the current release's kr was started by the release's own path"
    );
    assert!(
        !path.starts_with(home.store.current_link()),
        "and not through the link"
    );
    assert_eq!(
        words.get(2..5),
        Some(
            &[
                "host".to_owned(),
                "update".to_owned(),
                "--archive".to_owned()
            ][..]
        ),
        "for an update from the archive"
    );
    // The stand-in holds nothing of its own, so the command holds the release while it waits.
    assert!(
        home.store.held(one.name()).expect("asks"),
        "the release is held until the update has ended"
    );
    // The update ends, and the command goes on as the release that is current.
    std::fs::write(&end, b"").expect("the stand-in ends");
    let status = started.child.wait().expect("the command ends");
    assert!(status.success(), "{status}");
}

/// KR-REQ-26.03: a release older than the one the host runs is not put in the store, and the
/// command runs as the release that is current.
#[test]
fn a_package_managers_older_release_leaves_the_current_one_running() {
    let home = Home::new();
    let one = Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1);
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let newer = home.prefix("Cellar", &two);
    assert!(home.first_command(&kr(&newer)).0.status.success());

    let older = home.prefix("Cellar", &one);
    let (ran, shown) = home.first_command(&kr(&older));
    assert!(ran.status.success(), "{}", said(&ran));
    assert!(said(&ran).contains("no newer"), "{}", said(&ran));
    assert!(
        shown.get("state_root").is_some(),
        "the command ran: {shown}"
    );
    assert_eq!(
        home.store.current().expect("reads"),
        Some(two.name().clone())
    );
    assert!(
        !home.store.release_directory(one.name()).exists(),
        "the older release was not put in the store"
    );
}

/// KR-REQ-27.05, full disks: a notice that standard error refuses does not stop the command. The
/// older release says that it is no newer than the current one, as the case above shows, and with
/// standard error full there is nowhere to say it. That line is the only one this process writes
/// before the store's `kr` replaces it, and the replacement starts with no memory of it: the
/// command runs and ends as it would have, and the notice is lost, as any line that standard error
/// refuses is. The case shows that the command ran, with the same roots as with room and the status
/// 0, and that nothing panicked on the refused line.
#[cfg(target_os = "linux")]
#[test]
fn a_notice_standard_error_refuses_is_lost_and_the_command_still_runs_as_the_stores_kr() {
    let home = Home::new();
    let one = Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1);
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let newer = home.prefix("Cellar", &two);
    assert!(home.first_command(&kr(&newer)).0.status.success());
    let older = home.prefix("Cellar", &one);

    // The control: with room, the notice is said and the command runs as the current release,
    // printing the roots it was asked for.
    let control = home.run(&kr(&older), &["host", "paths"]);
    assert!(control.status.success(), "{}", said(&control));
    assert!(
        String::from_utf8_lossy(&control.stderr).contains("no newer"),
        "{}",
        said(&control)
    );
    assert!(
        !control.stdout.is_empty(),
        "the command ran: {}",
        said(&control)
    );

    let refused = home.run_on_a_full_stream(&kr(&older), &["host", "paths"]);
    assert_eq!(
        refused.status.code(),
        Some(0),
        "the lost notice does not end the command: {}",
        said(&refused)
    );
    assert_eq!(
        String::from_utf8_lossy(&refused.stdout),
        String::from_utf8_lossy(&control.stdout),
        "the command printed the roots it was asked for"
    );
}

/// KR-REQ-26.03: a release a rollback left in the store is not switched back to by running the
/// package manager's `kr` for it.
#[test]
fn a_release_kept_after_a_rollback_is_not_switched_back_to() {
    let home = Home::new();
    let one = Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1);
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let first = home.prefix("Cellar", &one);
    assert!(home.first_command(&kr(&first)).0.status.success());
    let second = home.prefix("Cellar", &two);
    assert!(home.first_command(&kr(&second)).0.status.success());
    let store_kr = home.store.stable(Program::Kr);
    let rolled = home.run(&store_kr, &["host", "rollback"]);
    assert!(rolled.status.success(), "{}", said(&rolled));
    assert_eq!(
        home.store.current().expect("reads"),
        Some(one.name().clone())
    );

    let (ran, _) = home.first_command(&kr(&second));
    assert!(ran.status.success(), "{}", said(&ran));
    assert_eq!(
        home.store.current().expect("reads"),
        Some(one.name().clone()),
        "the rollback stands"
    );
}

/// KR-REQ-26.03: a release that an update left staged because it waited is offered again at the next
/// command, and the host switches to it once nothing holds it. The release kept after a rollback is
/// the control: it is not offered, and the rollback stands.
#[test]
fn a_release_an_update_left_staged_is_offered_again() {
    let home = Home::new();
    let one = Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1);
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let first = home.prefix("Cellar", &one);
    assert!(home.first_command(&kr(&first)).0.status.success());

    // An update that waited for a live worker left the new release in the store, staged for the
    // next attempt, and made nothing current.
    let directory = home.store.release_directory(two.name());
    two.write(&directory);
    start_each_once(&directory);
    std::fs::write(
        home.store.record(),
        serde_json::json!({
            "format": kr_cli::update::RECORD_FORMAT,
            "previous": null,
            "staged": two.name().as_str(),
        })
        .to_string(),
    )
    .expect("the record");

    let second = home.prefix("Cellar", &two);
    let (taken, _) = home.first_command(&kr(&second));
    assert!(taken.status.success(), "{}", said(&taken));
    assert_eq!(
        home.store.current().expect("reads"),
        Some(two.name().clone()),
        "the staged release is made current at the next command: {}",
        said(&taken)
    );
}

/// KR-REQ-26.03: a package manager's copy of the release already current takes ownership of the
/// store, since the store's copy is that release byte for byte; a copy that only has its name does
/// not, and is refused.
#[test]
fn a_package_manager_takes_over_the_release_that_is_current_only_by_its_manifest() {
    let home = Home::new();
    let one = Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1);
    let by_hand = home.prefix("unpacked", &one);
    let installed = home.run(&kr(&by_hand), &["host", "install"]);
    assert!(installed.status.success(), "{}", said(&installed));
    assert_eq!(kr_cli::update::installer(&home.store).expect("reads"), None);

    let tree = home.prefix("Cellar", &one);
    let (ran, _) = home.first_command(&kr(&tree));
    assert!(ran.status.success(), "{}", said(&ran));
    assert_eq!(
        kr_cli::update::installer(&home.store)
            .expect("reads")
            .as_deref(),
        Some("homebrew")
    );

    // The control: a tree of the same name that is another release's manifest is not that release.
    let other = Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 7);
    let forged = home.prefix("Caskroom", &other);
    let (refused, shown) = home.first_command(&kr(&forged));
    assert!(!refused.status.success(), "{}", said(&refused));
    assert!(shown.get("state_root").is_none(), "the command did not run");
}

/// KR-REQ-26.03: a release the current one refuses stops the commands that need it admitted, and the
/// refusal names the store's own `kr`; `kr host versions` and `kr host rollback` do not need it
/// admitted, and run as the store's copy of the release that is current.
#[test]
fn a_refused_release_does_not_hold_back_the_commands_that_recover() {
    let home = Home::new();
    let one = Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1);
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let first = home.prefix("Cellar", &one);
    assert!(home.first_command(&kr(&first)).0.status.success());
    let second = home.prefix("Cellar", &two);
    std::fs::write(second.join(module_tree()[0].0), "# something else\n").expect("changed");

    let (refused, shown) = home.first_command(&kr(&second));
    assert!(!refused.status.success(), "{}", said(&refused));
    assert!(shown.get("state_root").is_none(), "the command did not run");
    let store_kr = home.store.stable(Program::Kr).display().to_string();
    assert!(
        said(&refused).contains(&store_kr),
        "the refusal names the store's own kr: {}",
        said(&refused)
    );

    let (listed, versions) = home.versions(&kr(&second));
    assert!(listed.status.success(), "{}", said(&listed));
    assert_eq!(versions["releases"][0]["release"], one.name().as_str());
    // The store's copy answers a rollback, and has none to go back to: a `kr` of the prefix would
    // say it is not of an installed release.
    let rolled = home.run(&kr(&second), &["host", "rollback"]);
    assert!(!rolled.status.success(), "{}", said(&rolled));
    assert!(
        said(&rolled).contains("no release it was on before"),
        "{}",
        said(&rolled)
    );
    assert_eq!(
        home.store.current().expect("reads"),
        Some(one.name().clone())
    );
}

/// KR-REQ-26.09: the automatic update and the policy command run as the `kr` of the release that is
/// current, and a newer release that a package manager put in its prefix is not admitted first: the
/// host's policy is read before any release is switched to, so a manual policy leaves the host on
/// the release it is on.
#[test]
fn a_package_managers_newer_kr_does_not_switch_the_host_before_the_policy_is_read() {
    let home = Home::new();
    let one = Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1);
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let first = home.prefix("Cellar", &one);
    assert!(home.first_command(&kr(&first)).0.status.success());
    let second = home.prefix("Cellar", &two);
    let stays = |what: &str| {
        assert_eq!(
            home.store.current().expect("reads"),
            Some(one.name().clone()),
            "{what}: the host is on its own release"
        );
        assert!(
            !home.store.release_directory(two.name()).exists(),
            "{what}: the release in the prefix was admitted"
        );
    };

    // No document: the policy is manual, and the run does nothing.
    let skipped = home.run(&kr(&second), &["--json", "host", "update", "--automatic"]);
    assert!(skipped.status.success(), "{}", said(&skipped));
    let shown: Value = serde_json::from_slice(&skipped.stdout).expect("a document");
    assert!(
        shown["skipped"]
            .as_str()
            .is_some_and(|why| why.contains("update policy is manual")),
        "{shown}"
    );
    stays("an automatic run with no document");

    // The policy command is the store's `kr`'s too.
    let chosen = home.run(&kr(&second), &["host", "update", "--policy", "manual"]);
    assert!(chosen.status.success(), "{}", said(&chosen));
    stays("the policy command");

    // A document that says automatic, on a host a package manager keeps: the store's `kr` refuses.
    let path = home.host.tree.environment().state_dir().join("config.json");
    std::fs::create_dir_all(path.parent().expect("a folder")).expect("a folder");
    let document = serde_json::json!({
        "level": 10,
        "updates": { "policy": "automatic", "source": "https://updates.example/channel" },
    });
    std::fs::write(&path, serde_json::to_vec(&document).expect("a document")).expect("written");
    std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600))
        .expect("a mode");
    let refused = home.run(&kr(&second), &["host", "update", "--automatic"]);
    assert_eq!(refused.status.code(), Some(1), "{}", said(&refused));
    assert!(
        said(&refused).contains("package manager"),
        "{}",
        said(&refused)
    );
    stays("an automatic run on a host a package manager keeps");
}

/// KR-REQ-26.03: an update that fails once it has staged the release is refused once. The release
/// is not offered again at each command, which would repack it and fail again.
#[test]
fn an_update_that_fails_after_it_staged_the_release_is_not_offered_again() {
    let home = Home::new();
    let one = Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1);
    let first = home.prefix("Cellar", &one);
    assert!(home.first_command(&kr(&first)).0.status.success());

    // A store listed in a way the current kr does not know: the update stages the release and then
    // refuses the switch, before anything stops.
    let mut stores = release_stores();
    stores.push(ReleaseStore {
        store: "ledgers".to_owned(),
        scope: StoreScope::Unknown,
        path: "ledgers.sqlite".to_owned(),
        recording: Recording::SqliteUserVersion,
        version: 1,
        migrates_from: 1,
        reads_through: None,
    });
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2).reading(stores);
    let second = home.prefix("Cellar", &two);
    let (refused, _) = home.first_command(&kr(&second));
    assert!(!refused.status.success(), "{}", said(&refused));
    assert!(
        said(&refused).contains("was not admitted"),
        "{}",
        said(&refused)
    );
    assert!(
        home.store.release_directory(two.name()).exists(),
        "the update staged the release before it refused the switch"
    );

    let (again, shown) = home.first_command(&kr(&second));
    assert!(again.status.success(), "{}", said(&again));
    assert!(
        said(&again).contains("is in this host's store already"),
        "{}",
        said(&again)
    );
    assert!(
        shown.get("state_root").is_some(),
        "the command ran: {shown}"
    );
    assert_eq!(
        home.store.current().expect("reads"),
        Some(one.name().clone())
    );
}

/// The mode a directory carries, as the permission bits.
fn mode_of(directory: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;

    std::fs::metadata(directory)
        .unwrap_or_else(|error| panic!("{}: {error}", directory.display()))
        .permissions()
        .mode()
        & 0o777
}

/// KR-REQ-24.26: an install into a home that has no KalaReach directory, under the umask a login
/// starts with, makes the store, the directories above it that were missing and every directory
/// of the store outside the installed releases owner-only, the directory that a macOS host also
/// takes for its state included, so that the host's next command accepts it. The directories of an
/// installed release are read-only by design, and what the next command makes is not walked.
#[test]
fn an_install_into_a_fresh_home_makes_the_store_and_the_directories_above_it_owner_only() {
    let home = Home::new();
    let one = Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1);
    let by_hand = home.prefix("unpacked", &one);
    assert!(
        !home.store.root().exists(),
        "the home has nothing of KalaReach's"
    );

    let installed = home.run_as_a_person(&kr(&by_hand), &["host", "install"]);
    assert!(installed.status.success(), "{}", said(&installed));

    // The walk starts at the store and at each directory above it up to the home, and goes down
    // from each into every directory it holds, so it covers the store's tree and the parents the
    // install made. An installed release is read-only by design, so it stops at `versions`.
    let mut pending = vec![home.store.root().to_path_buf()];
    let mut above = home.store.root().parent().map(Path::to_path_buf);
    while let Some(directory) = above.filter(|directory| *directory != home.home) {
        pending.push(directory.clone());
        above = directory.parent().map(Path::to_path_buf);
    }
    let mut made = 0;
    while let Some(directory) = pending.pop() {
        assert_eq!(
            mode_of(&directory),
            0o700,
            "{} is made by the install",
            directory.display()
        );
        made += 1;
        if directory.file_name().is_some_and(|name| name == "versions") {
            continue;
        }
        for entry in std::fs::read_dir(&directory)
            .expect("a directory")
            .flatten()
        {
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                pending.push(entry.path());
            }
        }
    }
    assert!(made > 5, "the install made the store's directories: {made}");

    // What the person runs next, as the store's own copy: on macOS the state root is the directory
    // above the store, and the command refuses one that is open to others.
    let started = home.run_as_a_person(
        &home.store.stable(Program::Kr),
        &["host", "startup", "--set", "standalone"],
    );
    assert!(started.status.success(), "{}", said(&started));
}

/// KR-REQ-24.26: a host's state directory that is open to others, as the first tester release left
/// it on macOS, is refused, and the refusal names the command that mends it; the command mends it.
#[test]
fn a_state_directory_that_is_open_to_others_is_refused_with_the_command_that_mends_it() {
    use std::os::unix::fs::PermissionsExt as _;

    let home = Home::new();
    let one = Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1);
    let by_hand = home.prefix("unpacked", &one);
    let installed = home.run_as_a_person(&kr(&by_hand), &["host", "install"]);
    assert!(installed.status.success(), "{}", said(&installed));
    let program = home.store.stable(Program::Kr);

    let paths = home.run_as_a_person(&program, &["--json", "host", "paths"]);
    let shown: Value = serde_json::from_slice(&paths.stdout).expect("the roots as JSON");
    let state = PathBuf::from(shown["state_root"].as_str().expect("the state root"));
    std::fs::create_dir_all(&state).expect("the state root");
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o755)).expect("opened");

    let refused = home.run_as_a_person(&program, &["host", "startup", "--set", "standalone"]);
    assert!(!refused.status.success(), "{}", said(&refused));
    let remedy = format!("chmod 700 '{}'", state.display());
    assert!(
        said(&refused).contains(&remedy),
        "the refusal names `{remedy}`: {}",
        said(&refused)
    );

    // The command the refusal names, run as the person would run it.
    let mended = Command::new("/bin/sh")
        .args(["-c", &remedy])
        .status()
        .expect("chmod runs");
    assert!(mended.success());
    let started = home.run_as_a_person(&program, &["host", "startup", "--set", "standalone"]);
    assert!(started.status.success(), "{}", said(&started));
}

/// KR-REQ-24.26: a host's state directory whose access list lets another account in, here every
/// account listing and searching it, is refused, and the refusal names no command, since the mode a
/// command would set leaves the list as it was: the directory is refused again once the person has
/// changed its mode.
#[cfg(target_os = "macos")]
#[test]
fn a_state_directory_whose_access_list_lets_another_account_in_is_refused_without_a_command() {
    use std::os::unix::fs::PermissionsExt as _;

    let home = Home::new();
    let one = Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1);
    let by_hand = home.prefix("unpacked", &one);
    let installed = home.run_as_a_person(&kr(&by_hand), &["host", "install"]);
    assert!(installed.status.success(), "{}", said(&installed));
    let program = home.store.stable(Program::Kr);

    let paths = home.run_as_a_person(&program, &["--json", "host", "paths"]);
    let shown: Value = serde_json::from_slice(&paths.stdout).expect("the roots as JSON");
    let state = PathBuf::from(shown["state_root"].as_str().expect("the state root"));
    std::fs::create_dir_all(&state).expect("the state root");
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o755)).expect("opened");
    let listed = Command::new("/bin/chmod")
        .arg("+a")
        .arg("group:everyone allow list,search")
        .arg(&state)
        .status()
        .expect("chmod runs");
    assert!(listed.success(), "an access entry is added");

    let refused = home.run_as_a_person(&program, &["host", "startup", "--set", "standalone"]);
    assert!(!refused.status.success(), "{}", said(&refused));
    let refusal = format!("{} is not owner-only", state.display());
    assert!(
        said(&refused).contains(&refusal),
        "the refusal names the directory: {}",
        said(&refused)
    );
    assert!(
        !said(&refused).contains("chmod"),
        "no command is named for a directory a mode does not mend: {}",
        said(&refused)
    );

    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).expect("closed");
    let again = home.run_as_a_person(&program, &["host", "startup", "--set", "standalone"]);
    assert!(!again.status.success(), "{}", said(&again));
    assert!(
        said(&again).contains(&refusal) && !said(&again).contains("chmod"),
        "the entry still lets that account in: {}",
        said(&again)
    );
}

/// The variable that names the program image whose start of its security library fails.
const DOWN: &str = "KR_TEST_CRYPTO_DOWN";

/// The words of the failed start, as `kr` writes them on standard error.
const FAILED_START: &str = "cannot start its security library";

impl Home {
    /// Runs `program` with the start of the library failed for the file `down`: the variable names
    /// the file, so one `kr` of the test fails and every other starts as it does.
    fn run_failing_for(&self, down: &Path, program: &Path, arguments: &[&str]) -> Output {
        let image = std::fs::canonicalize(down).expect("the file whose start fails");
        let child = self
            .command(program, arguments)
            .env(DOWN, image)
            .spawn()
            .unwrap_or_else(|error| panic!("{} did not start: {error}", program.display()));
        finish_within(child, Duration::from_secs(300))
    }
}

/// KR-REQ-26.03: a copy of a release that is being removed says so and does not say that its
/// library cannot start, where it cannot: the release's hold comes first.
#[test]
fn a_release_being_removed_is_refused_before_the_library_is_asked() {
    let home = Home::new();
    let one = Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1);
    home.store
        .create_directories()
        .expect("the store's directories");
    std::fs::write(home.store.record(), an_empty_record()).expect("the store's record");
    let removing = home.store.trash().join(format!("{}-leaving", one.name()));
    one.write(&removing);
    let program = kr(&removing);

    let refused = home.run_failing_for(&program, &program, &["host", "versions"]);
    assert!(!refused.status.success(), "{}", said(&refused));
    assert_ne!(refused.status.code(), Some(69), "{}", said(&refused));
    assert!(
        said(&refused).contains("is being removed from this host"),
        "{}",
        said(&refused)
    );
    assert!(!said(&refused).contains(FAILED_START), "{}", said(&refused));
}

/// KR-REQ-26.03: a package manager's copy whose library cannot start hands `host versions`, `host
/// rollback` and `doctor` to the store's copy of the release that is current, which answers, and
/// admits nothing: the handover comes first.
#[test]
fn a_prefix_copy_whose_library_cannot_start_hands_the_recovery_commands_to_the_store() {
    let home = Home::new();
    let one = Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1);
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let first = home.prefix("Cellar", &one);
    assert!(home.first_command(&kr(&first)).0.status.success());
    let second = home.prefix("Cellar", &two);
    let program = kr(&second);

    let listed = home.run_failing_for(&program, &program, &["--json", "host", "versions"]);
    assert!(listed.status.success(), "{}", said(&listed));
    let versions: Value = serde_json::from_slice(&listed.stdout).expect("one document");
    assert_eq!(versions["releases"][0]["release"], one.name().as_str());

    let rolled = home.run_failing_for(&program, &program, &["host", "rollback"]);
    assert_ne!(rolled.status.code(), Some(69), "{}", said(&rolled));
    assert!(
        said(&rolled).contains("no release it was on before"),
        "{}",
        said(&rolled)
    );

    // The store's copy has no host to ask, and says so: it is that copy that answered.
    let doctor = home.run_failing_for(&program, &program, &["doctor"]);
    assert_ne!(doctor.status.code(), Some(69), "{}", said(&doctor));
    assert!(!said(&doctor).contains(FAILED_START), "{}", said(&doctor));

    assert_eq!(
        home.store.current().expect("reads"),
        Some(one.name().clone())
    );
    assert!(
        !home.store.release_directory(two.name()).exists(),
        "the prefix copy admitted nothing"
    );
}

/// KR-REQ-26.03: every other command of a package manager's copy whose library cannot start is
/// stopped before the copy is admitted: no store is made for a host that has none, and a store that
/// has a release is not given the copy's.
#[test]
fn a_prefix_copy_whose_library_cannot_start_admits_nothing() {
    let home = Home::new();
    let one = Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1);
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);

    // No store at all.
    let first = home.prefix("Cellar", &one);
    let program = kr(&first);
    for arguments in [&["host", "paths"][..], &["new"], &["host", "install"]] {
        let stopped = home.run_failing_for(&program, &program, arguments);
        assert_eq!(
            stopped.status.code(),
            Some(69),
            "{arguments:?}: {}",
            said(&stopped)
        );
        assert!(said(&stopped).contains(FAILED_START), "{}", said(&stopped));
    }
    assert!(!home.store.is_store(), "no store was made");

    // A store whose current release is the first, and a newer copy in the prefix.
    assert!(home.first_command(&program).0.status.success());
    let second = home.prefix("Cellar", &two);
    let newer = kr(&second);
    let installer = kr_cli::update::installer(&home.store).expect("reads");
    for arguments in [&["host", "paths"][..], &["new"], &["host", "install"]] {
        let stopped = home.run_failing_for(&newer, &newer, arguments);
        assert_eq!(
            stopped.status.code(),
            Some(69),
            "{arguments:?}: {}",
            said(&stopped)
        );
    }
    assert_eq!(
        home.store.current().expect("reads"),
        Some(one.name().clone())
    );
    assert!(
        !home.store.release_directory(two.name()).exists(),
        "the newer copy was not admitted"
    );
    assert_eq!(
        kr_cli::update::installer(&home.store).expect("reads"),
        installer
    );
}

/// KR-REQ-26.03: a package manager's copy whose store has no current release to hand over to runs as
/// itself, and the check applies to it.
#[test]
fn a_prefix_copy_with_no_current_release_in_the_store_checks_its_own_library() {
    let home = Home::new();
    home.store
        .create_directories()
        .expect("the store's directories");
    std::fs::write(home.store.record(), an_empty_record()).expect("the store's record");
    let one = Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1);
    let tree = home.prefix("Cellar", &one);
    let program = kr(&tree);

    let stopped = home.run_failing_for(&program, &program, &["host", "versions"]);
    assert_eq!(stopped.status.code(), Some(69), "{}", said(&stopped));
    assert!(said(&stopped).contains(FAILED_START), "{}", said(&stopped));
}

/// KR-REQ-26.03: a store whose `kr` cannot start its library does not turn a healthy package
/// manager's copy of a newer release into a refusal that names the store's `kr`: the offer ends as
/// a wait does, the command goes on as the store's `kr`, which says what is wrong, and the record
/// of the update is as it was.
#[test]
fn a_store_kr_that_cannot_start_its_library_ends_an_offer_without_a_refusal_of_its_own() {
    let home = Home::new();
    let one = Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1);
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let first = home.prefix("Cellar", &one);
    assert!(home.first_command(&kr(&first)).0.status.success());
    let stores = home.store.stable(Program::Kr);
    let second = home.prefix("Cellar", &two);
    let record = std::fs::read(home.store.record()).expect("the store's record");

    let stopped = home.run_failing_for(&stores, &kr(&second), &["host", "paths"]);
    let said = said(&stopped);
    assert_eq!(stopped.status.code(), Some(69), "{said}");
    assert!(said.contains(FAILED_START), "{said}");
    assert!(!said.contains("was not admitted"), "{said}");
    assert!(!said.contains("runs the release that is current"), "{said}");
    assert_eq!(
        std::fs::read(home.store.record()).expect("the store's record"),
        record,
        "the record of the update is as it was"
    );
    assert_eq!(
        home.store.current().expect("reads"),
        Some(one.name().clone())
    );
}

/// The most that a case reads from the terminal of a program it runs: a program that writes more is
/// writing without end, and the case fails.
const MOST_READ_FROM_A_TERMINAL: usize = 1 << 20;

/// How long a program that a case runs at a terminal has to end.
const A_PROGRAM_AT_A_TERMINAL_ENDS_WITHIN: Duration = Duration::from_secs(120);

/// How long the reader of a terminal has to end once the program at its far end has.
const THE_READER_OF_A_TERMINAL_ENDS_WITHIN: Duration = Duration::from_secs(10);

/// A program that a case runs at a terminal of its own, and the thread that reads what it writes.
///
/// The reader keeps nothing and stops at a bound of bytes. The program is a child of the case: where
/// the case fails or its time is up, the program is ended through its own handle, unless it was
/// reaped already, and reaped, and the reader is joined, so that nothing the case started outlives
/// it.
struct AtATerminal {
    child: Box<dyn portable_pty::Child + Send + Sync>,
    reaped: bool,
    master: Option<Box<dyn portable_pty::MasterPty + Send>>,
    reader: Option<std::thread::JoinHandle<usize>>,
}

impl AtATerminal {
    fn start(command: &std::process::Command) -> Self {
        let terminal = portable_pty::native_pty_system()
            .openpty(portable_pty::PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("opens a terminal");
        let mut from_the_terminal = terminal.master.try_clone_reader().expect("a reader");
        let reader = std::thread::spawn(move || {
            let mut chunk = [0_u8; 4096];
            let mut taken = 0_usize;
            while taken < MOST_READ_FROM_A_TERMINAL {
                match std::io::Read::read(&mut from_the_terminal, &mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => taken += count,
                }
            }
            taken
        });
        let mut started = portable_pty::CommandBuilder::new(command.get_program());
        started.args(command.get_args());
        started.env_clear();
        for (name, value) in command.get_envs() {
            if let Some(value) = value {
                started.env(name, value);
            }
        }
        started.cwd(command.get_current_dir().expect("a working folder"));
        let child = terminal
            .slave
            .spawn_command(started)
            .expect("the package manager's kr starts");
        drop(terminal.slave);
        Self {
            child,
            reaped: false,
            master: Some(terminal.master),
            reader: Some(reader),
        }
    }

    /// Waits for the program to end by itself within `within`, and for the reader to reach the end
    /// of what it wrote. A program that does not end, or that writes more than the case reads, is a
    /// failure of the case, and the program is ended with it.
    fn ends_by_itself(&mut self, within: Duration) {
        let began = Instant::now();
        while !self.reaped {
            self.reaped = self.child.try_wait().expect("asks").is_some();
            assert!(
                self.reaped || began.elapsed() < within,
                "the program did not end within {within:?}"
            );
            if !self.reaped {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        // Nothing holds the terminal's far end any more, so the reader reaches its end.
        drop(self.master.take());
        let reader = self.reader.take().expect("the reader was held");
        let began = Instant::now();
        while !reader.is_finished() {
            assert!(
                began.elapsed() < THE_READER_OF_A_TERMINAL_ENDS_WITHIN,
                "the reader of the terminal did not end after the program had"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let taken = reader.join().expect("the reader does not panic");
        assert!(
            taken < MOST_READ_FROM_A_TERMINAL,
            "the program wrote {taken} bytes or more to its terminal"
        );
    }
}

impl Drop for AtATerminal {
    fn drop(&mut self) {
        if !self.reaped {
            // Through its own handle, and only while it is not reaped: a number that was reaped may
            // be another process's.
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        drop(self.master.take());
        if let Some(reader) = self.reader.take() {
            let began = Instant::now();
            while !reader.is_finished() && began.elapsed() < THE_READER_OF_A_TERMINAL_ENDS_WITHIN {
                std::thread::sleep(Duration::from_millis(10));
            }
            if reader.is_finished() {
                let _ = reader.join();
            }
        }
    }
}

/// A package manager's `kr` hands the store's `kr` the words the parser read, not the line as it
/// was typed: `kr` alone at a terminal is `kr new`, so a release that is older than that rule and
/// takes no bare line is handed the word it needs. Every other line goes on as it was typed, at a
/// terminal and away from one.
///
/// The store's `kr` is a program that writes down the words it was started with.
#[test]
fn a_package_managers_kr_hands_the_store_s_kr_the_words_the_parser_read() {
    let home = Home::new();
    let one = Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1);
    let first = home.prefix("Cellar", &one);
    assert!(home.first_command(&kr(&first)).0.status.success());
    let directory = home.store.release_directory(one.name());
    writable(&directory);
    let program = home.store.release_program(one.name(), Program::Kr);
    std::fs::remove_file(&program).expect("the release's kr goes");
    let record = home.host.scratch("handover").join("words");
    kr_ipc::testing::place_script(
        &program,
        format!(
            "#!/bin/sh\nprintf 'count=%s\\n' \"$#\" > '{path}'\n\
             for word in \"$@\"; do printf 'word=%s\\n' \"$word\" >> '{path}'; done\n",
            path = record.display()
        ),
    );

    // The words the stand-in was started with, after a run of the package manager's `kr` on `line`
    // at a terminal, or with its standard streams away from one.
    let handed = |line: &[&str], at_a_terminal: bool| -> String {
        let _ = std::fs::remove_file(&record);
        if at_a_terminal {
            let command = home.command(&kr(&first), line);
            let mut program = AtATerminal::start(&command);
            program.ends_by_itself(A_PROGRAM_AT_A_TERMINAL_ENDS_WITHIN);
        } else {
            let output = home.run(&kr(&first), line);
            assert!(output.status.success(), "{}", said(&output));
        }
        std::fs::read_to_string(&record).expect("the store's kr was started and wrote its words")
    };

    assert_eq!(
        handed(&[], true),
        "count=1\nword=new\n",
        "kr alone at a terminal is handed over as kr new"
    );
    assert_eq!(
        handed(&["host", "paths"], true),
        "count=2\nword=host\nword=paths\n",
        "a line of two words is handed over as it was typed, at a terminal"
    );
    assert_eq!(
        handed(&["host", "paths"], false),
        "count=2\nword=host\nword=paths\n",
        "and away from one"
    );
}
