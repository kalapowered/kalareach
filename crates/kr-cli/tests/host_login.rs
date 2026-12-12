//! The boot choice of the service start and `kr host linger`: what each one writes, runs and
//! refuses.
//!
//! Every case works in a temporary host of its own. The `kr` it starts has one folder as its whole
//! search path, and that folder holds recording stand-ins for `systemctl`, `loginctl` and `sudo`:
//! no case reaches a service manager, a login manager or a privilege of the machine it runs on, and
//! every write of a case lies inside its own folder. A case that needs a first start starts a real
//! daemon in its own host and ends it through the host's own stop command.

#![cfg(target_os = "linux")]

use std::fs;
use std::os::unix::fs::{PermissionsExt as _, symlink};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use kr_cli::service_manager::{BOOT_SECTION, Keys, boot_refusal};
use kr_crypto::store::{KeyOwner, StoreKind, open_store, recorded_store_kind, stand_in::Switch};
use kr_ipc::testing::TempHost;

/// How long one command of a case may run before the case fails and ends it.
const BOUND: Duration = Duration::from_secs(90);

/// The five tools the stand-ins use, linked into the folder that is a `kr`'s whole search path, each
/// by its full path. Beside the three stand-ins they are everything a case can reach by name: no
/// program of the machine's own service manager or login manager is.
const LINKED: [(&str, &str); 5] = [
    ("awk", "/usr/bin/awk"),
    ("ln", "/usr/bin/ln"),
    ("mkdir", "/usr/bin/mkdir"),
    ("rm", "/usr/bin/rm"),
    ("tr", "/usr/bin/tr"),
];

/// The stand-in for `systemctl --user`: it records the call and answers what a user manager that
/// loads the unit kr wrote would.
const SYSTEMCTL: &str = r#"#!/bin/sh
echo "systemctl $*" >> "@CALLS@"
while [ "$#" -gt 0 ]; do
  case "$1" in
    --user|--no-pager|--no-ask-password) shift ;;
    *) break ;;
  esac
done
verb="$1"
shift
case "$verb" in
  show)
    # The presence of this file makes the manager give no answer to the question whether it runs:
    # the command waits on the named pipe, and the caller's bound ends it.
    case "$*" in *--property=Version*)
      if [ -f "@UNANSWERED@" ]; then read -r _ < "@GATE@"; fi
      echo 255; exit 0 ;;
    esac
    unit="$1"
    file="@UNITS@/$unit"
    if [ ! -f "$file" ]; then echo "LoadState=not-found"; exit 0; fi
    cmd=$(awk '/^ExecStart=/ { sub(/^ExecStart=/, ""); print }' "$file" | tr -d '"')
    cmd="${cmd#:}"
    prog="${cmd%% *}"
    echo "LoadState=loaded"
    echo "FragmentPath=$file"
    echo "NeedDaemonReload=no"
    echo "DropInPaths="
    echo "Type=exec"
    echo "ExecStartEx={ path=$prog ; argv[]=$cmd ; flags=no-env-expand ; start_time=[n/a] ; stop_time=[n/a] ; pid=0 ; code=(null) ; status=0/0 }"
    exit 0 ;;
  disable)
    if [ -f "@UNITS@/$1" ]; then echo "disable saw the unit file" >> "@CALLS@"
    else echo "disable saw no unit file" >> "@CALLS@"; fi
    exit 0 ;;
  daemon-reload) exit 0 ;;
  is-enabled)
    # The presence of this file makes the manager give no answer at all: it prints no state.
    if [ -f "@UNASKED@" ]; then echo "Failed to connect to the user manager" >&2; exit 1; fi
    # The presence of this file makes the manager say that nothing is enabled, whatever an enable
    # call did.
    if [ -f "@NOTENABLED@" ]; then echo disabled; exit 1; fi
    if [ -L "@UNITS@/default.target.wants/$1" ]; then echo enabled; exit 0; fi
    echo disabled; exit 1 ;;
  enable)
    wants="@UNITS@/default.target.wants"
    mkdir -p "$wants"
    if [ ! -L "$wants/$1" ]; then ln -s "@UNITS@/$1" "$wants/$1"; fi
    exit 0 ;;
  *) exit 1 ;;
esac
"#;

/// The stand-in for `loginctl`: lingering is a word in a file, and a file can make the system
/// refuse.
const LOGINCTL: &str = r#"#!/bin/sh
echo "loginctl $*" >> "@CALLS@"
while [ "$#" -gt 0 ]; do
  case "$1" in
    --no-pager|--no-ask-password) shift ;;
    *) break ;;
  esac
done
case "$1" in
  show-user)
    case "$*" in *--property=Name*) echo kruser; exit 0 ;; esac
    # A program that this one starts and that keeps the answer's pipe open until the case ends.
    if [ -p "@GATE@" ]; then ( read -r _ < "@GATE@" ) & fi
    read -r value < "@LINGER@"; echo "$value"; exit 0 ;;
  enable-linger)
    if [ -f "@REFUSE@" ]; then echo "Interactive authentication required." >&2; exit 1; fi
    echo yes > "@LINGER@"; : > "@LOGIND@/kruser"
    if [ -f "@HALF@" ]; then exit 1; fi
    exit 0 ;;
  disable-linger)
    if [ -f "@REFUSE@" ]; then exit 1; fi
    echo no > "@LINGER@"; rm -f "@LOGIND@/kruser"; exit 0 ;;
  *) exit 1 ;;
esac
"#;

/// The stand-in for `sudo`: no command of this program may use it, so it records and fails.
const SUDO: &str = r#"#!/bin/sh
echo "sudo $*" >> "@CALLS@"
exit 1
"#;

/// One temporary host, the folder that is a `kr`'s whole search path, and what the stand-ins keep.
struct World {
    tools: PathBuf,
    calls: PathBuf,
    units: PathBuf,
    linger: PathBuf,
    refuse: PathBuf,
    // Where the stand-in login manager keeps the file it makes for the user who lingers.
    logind: PathBuf,
    // The presence of this file makes an enable that is carried out end with a failure.
    half: PathBuf,
    home: PathBuf,
    // Last, so that it is dropped after every field that names a place inside it.
    host: TempHost,
}

impl World {
    fn new() -> Self {
        let host = TempHost::create();
        let root = host.root().to_path_buf();
        let world = Self {
            tools: root.join("tools"),
            calls: root.join("calls.log"),
            units: root.join("home/.config/systemd/user"),
            linger: root.join("linger-setting"),
            refuse: root.join("linger-refused"),
            logind: root.join("logind"),
            half: root.join("linger-half-done"),
            home: root.join("home"),
            host,
        };
        fs::create_dir_all(&world.tools).expect("the tools folder");
        fs::create_dir_all(&world.logind).expect("the login manager's folder");
        fs::create_dir_all(&world.home).expect("the home folder");
        // Owner only, whatever the umask: the check of who can write a unit's folders reads it.
        fs::set_permissions(&world.home, fs::Permissions::from_mode(0o700)).expect("a mode");
        fs::write(&world.linger, "no\n").expect("the lingering setting");
        for (name, text) in [
            ("systemctl", SYSTEMCTL),
            ("loginctl", LOGINCTL),
            ("sudo", SUDO),
        ] {
            let text = text
                .replace("@CALLS@", &world.calls.display().to_string())
                .replace("@UNITS@", &world.units.display().to_string())
                .replace("@LINGER@", &world.linger.display().to_string())
                .replace("@REFUSE@", &world.refuse.display().to_string())
                .replace("@LOGIND@", &world.logind.display().to_string())
                .replace("@HALF@", &world.half.display().to_string())
                .replace("@GATE@", &world.gate().display().to_string())
                .replace("@NOTENABLED@", &world.not_enabled().display().to_string())
                .replace("@UNASKED@", &world.unasked().display().to_string())
                .replace("@UNANSWERED@", &world.unanswered().display().to_string());
            let file = world.tools.join(name);
            fs::write(&file, text).expect("a stand-in");
            fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).expect("a mode");
        }
        for (name, target) in LINKED {
            symlink(target, world.tools.join(name)).expect("a link to a tool");
        }
        world
    }

    /// Whether the folder that is a `kr`'s whole search path holds the three stand-ins and the
    /// links to the five tools they use, each link to the tool's full path, and nothing else.
    fn tools_are_exactly_the_stand_ins_and_the_links(&self) -> bool {
        let mut found: Vec<(String, Option<PathBuf>)> = fs::read_dir(&self.tools)
            .expect("the tools")
            .flatten()
            .map(|entry| {
                (
                    entry.file_name().to_string_lossy().into_owned(),
                    fs::read_link(entry.path()).ok(),
                )
            })
            .collect();
        found.sort();
        let mut expected: Vec<(String, Option<PathBuf>)> = ["loginctl", "sudo", "systemctl"]
            .into_iter()
            .map(|name| (name.to_owned(), None))
            .chain(
                LINKED
                    .into_iter()
                    .map(|(name, target)| (name.to_owned(), Some(PathBuf::from(target)))),
            )
            .collect();
        expected.sort();
        found == expected
    }

    /// Runs this installation's `kr` in the host, with the tools folder as its whole search path
    /// and `extra` beside the variables a case gives every command.
    fn kr(&self, arguments: &[&str], extra: &[(&str, &str)]) -> Done {
        self.kr_at(
            std::path::Path::new(env!("CARGO_BIN_EXE_kr")),
            arguments,
            extra,
        )
    }

    /// [`World::kr`] for the `kr` at `program`.
    fn kr_at(&self, program: &std::path::Path, arguments: &[&str], extra: &[(&str, &str)]) -> Done {
        self.kr_in_folder(program, None, arguments, extra)
    }

    /// [`World::kr`] run from `folder`, where there is one: the command's current folder.
    fn kr_from(
        &self,
        folder: &std::path::Path,
        arguments: &[&str],
        extra: &[(&str, &str)],
    ) -> Done {
        self.kr_in_folder(
            std::path::Path::new(env!("CARGO_BIN_EXE_kr")),
            Some(folder),
            arguments,
            extra,
        )
    }

    fn kr_in_folder(
        &self,
        program: &std::path::Path,
        folder: Option<&std::path::Path>,
        arguments: &[&str],
        extra: &[(&str, &str)],
    ) -> Done {
        // The one entry of the search path is the folder of stand-ins and the links, and nothing
        // else: no program of the machine's own service manager is in reach.
        assert!(
            self.tools_are_exactly_the_stand_ins_and_the_links(),
            "the search path holds the three stand-ins and the five links and nothing else"
        );
        let mut command = Command::new(program);
        command
            .args(arguments)
            .env_clear()
            .env("HOME", &self.home)
            .env("PATH", &self.tools)
            // The check of who can write a unit's program and folders stops at the top of the
            // case's own tree: the build host's temporary folders stand under a folder that every
            // account can write, and a program outside the tree is not looked at.
            .env("KR_TESTING_WRITERS_TOP", self.host.root())
            .env("KR_TESTING_LOGIN_FOLDER", &self.logind)
            .env(
                kr_ipc::paths::RUNTIME_DIR_VARIABLE,
                self.host.paths().runtime_root(),
            )
            .env(
                kr_ipc::paths::STATE_DIR_VARIABLE,
                self.host.paths().state_root(),
            );
        // The started `kr` gets the temporary folder this test program has, and none where this
        // program has none (a hosted runner's temporary folder is `/tmp` itself).
        if let Some(temporary) = std::env::var_os("TMPDIR") {
            command.env("TMPDIR", temporary);
        }
        for (name, value) in extra {
            command.env(name, value);
        }
        if let Some(folder) = folder {
            command.current_dir(folder);
        }
        self.bounded(command)
    }

    /// Runs `command` with its output in files of the case, not pipes, so that a daemon it starts
    /// cannot hold a pipe open, and ends it at [`BOUND`].
    fn bounded(&self, mut command: Command) -> Done {
        let out = self.host.root().join("out.log");
        let err = self.host.root().join("err.log");
        command
            .stdin(Stdio::null())
            .stdout(fs::File::create(&out).expect("an output file"))
            .stderr(fs::File::create(&err).expect("an error file"));
        let mut child = command.spawn().expect("the command starts");
        let deadline = Instant::now() + BOUND;
        let status = loop {
            match child.try_wait().expect("the command can be waited for") {
                Some(status) => break status,
                None if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
                None => {
                    // This case's own child, not collected yet. It is ended and then looked at for
                    // five seconds at most, and never waited for without an end.
                    let _ = child.kill();
                    let ended = Instant::now() + Duration::from_secs(5);
                    while child.try_wait().is_ok_and(|status| status.is_none())
                        && Instant::now() < ended
                    {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    panic!("a command of the case did not end within its bound");
                }
            }
        };
        Done {
            success: status.success(),
            said: format!(
                "{}{}",
                fs::read_to_string(&out).unwrap_or_default(),
                fs::read_to_string(&err).unwrap_or_default()
            ),
        }
    }

    /// Every call the stand-ins recorded, in order, without the options `kr` always gives.
    fn calls(&self) -> Vec<String> {
        fs::read_to_string(&self.calls)
            .unwrap_or_default()
            .lines()
            .map(|line| {
                line.replace(" --user", "")
                    .replace(" --no-pager", "")
                    .replace(" --no-ask-password", "")
            })
            .collect()
    }

    fn called(&self, start: &str) -> usize {
        self.calls()
            .iter()
            .filter(|line| line.starts_with(start))
            .count()
    }

    /// The unit file `kr host startup --set service` writes, where it is.
    fn unit(&self) -> Option<(String, String)> {
        let entry = fs::read_dir(&self.units).ok()?.flatten().find(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("kr-controller-")
        })?;
        Some((
            entry.file_name().to_string_lossy().into_owned(),
            fs::read_to_string(entry.path()).expect("the unit"),
        ))
    }

    fn secrets(&self) -> PathBuf {
        self.host.environment().secrets_dir()
    }

    /// The named pipe that a program started by the stand-in `loginctl` waits on, and that the
    /// stand-in `systemctl` waits on where the manager gives no answer, where it is there.
    fn gate(&self) -> PathBuf {
        self.host.root().join("gate")
    }

    /// The file whose presence makes the stand-in manager say that no unit is enabled.
    fn not_enabled(&self) -> PathBuf {
        self.host.root().join("enable-has-no-effect")
    }

    /// The file whose presence makes the stand-in manager give no answer to `is-enabled`.
    fn unasked(&self) -> PathBuf {
        self.host.root().join("manager-gives-no-answer")
    }

    /// The file whose presence makes the stand-in manager give no answer to the question whether
    /// it runs.
    fn unanswered(&self) -> PathBuf {
        self.host
            .root()
            .join("manager-does-not-answer-the-question")
    }

    fn marker(&self) -> PathBuf {
        self.host.paths().state_root().join("host-linger")
    }

    /// A real first start of this host: the standalone start is chosen and `kr host restart` starts
    /// a daemon, which makes the record of where the keys are kept. The returned guard ends the
    /// daemon through the host's own stop command when the case is over.
    fn first_start(&self) -> Daemon<'_> {
        let chosen = self.kr(&["host", "startup", "--set", "standalone"], &[]);
        assert!(
            chosen.success,
            "the standalone start is chosen: {}",
            chosen.said
        );
        let daemon = Daemon { world: self };
        let started = self.kr(&["host", "restart"], &[]);
        assert!(started.success, "the daemon starts: {}", started.said);
        daemon
    }
}

/// What a command of a case came to.
struct Done {
    success: bool,
    said: String,
}

/// A daemon that a case started in its own host, ended by the host's own stop command. Where that
/// stop fails, the end of a run in a process namespace of its own ends the daemon, and no signal of
/// the case reaches a process outside the case's own host.
struct Daemon<'a> {
    world: &'a World,
}

impl Drop for Daemon<'_> {
    fn drop(&mut self) {
        let _ = self.world.kr(&["host", "stop"], &[]);
    }
}

fn uid() -> u32 {
    kr_ipc::paths::current_uid()
}

/// Ends the case's premise check: a real first start recorded the directory, or, on a machine
/// whose first start finds a keyring, the keyring.
fn recorded(world: &World) -> Option<StoreKind> {
    recorded_store_kind(&world.secrets()).expect("a readable record")
}

/// Whether this machine's first start kept the host's keys in the owner-only directory. Where it
/// chose a keyring (a desktop with a keyring service), the cases that need the directory say that
/// they stand down: the boot choice is refused there, as the keyring case shows.
fn chose_the_directory(world: &World) -> bool {
    if recorded(world) == Some(StoreKind::FileFallback) {
        return true;
    }
    kr_ipc::testing::stand_down("this machine's first start keeps the keys in a keyring");
    false
}

#[test]
fn the_search_path_holds_only_the_stand_ins_and_the_links_to_their_tools() {
    let world = World::new();
    assert!(world.tools_are_exactly_the_stand_ins_and_the_links());
    for (name, target) in LINKED {
        assert!(
            std::path::Path::new(target).is_file(),
            "{name} links to {target}, which is there"
        );
    }
    // A further program in the folder is noticed.
    fs::write(world.tools.join("cat"), "").expect("a further program");
    assert!(!world.tools_are_exactly_the_stand_ins_and_the_links());
}

#[test]
fn a_plain_service_start_has_no_install_section_and_enables_nothing() {
    let world = World::new();
    let done = world.kr(&["host", "startup", "--set", "service"], &[]);
    assert!(done.success, "the service start is chosen: {}", done.said);
    let (_, unit) = world.unit().expect("the unit is written");
    assert!(
        !unit.contains("[Install]"),
        "the plain unit has no install section"
    );
    assert!(!unit.ends_with(BOOT_SECTION));
    assert_eq!(world.called("systemctl enable"), 0, "nothing is enabled");
}

#[test]
fn the_boot_choice_is_refused_before_any_write_where_the_first_start_left_no_record() {
    let world = World::new();
    assert_eq!(recorded(&world), None, "a fresh host has chosen nothing");
    let state = world.host.paths().state_root().to_path_buf();
    let state_before = tree_of(&state);
    let done = world.kr(&["host", "startup", "--set", "service", "--boot"], &[]);
    assert_eq!(
        tree_of(&state),
        state_before,
        "the refusal comes before any file, folder or lock is made: {}",
        done.said
    );
    assert!(!done.success, "no record, no boot start: {}", done.said);
    assert!(world.unit().is_none(), "no unit was written");
    assert!(
        !world
            .host
            .environment()
            .state_dir()
            .join("controller-service.json")
            .exists(),
        "no record of a service definition was made"
    );
    assert!(world.calls().is_empty(), "no outside tool was started");
}

#[test]
fn a_host_that_keeps_its_keys_in_the_keyring_gets_no_boot_start() {
    let world = World::new();
    // The choice is made by the library's own selection, as a first start makes it, with the
    // keyring standing open for the length of the call.
    {
        let switch = Switch::take("kalareach-host-login-case");
        let _open = switch.opens();
        let opened = open_store(
            "kalareach-host-login-case",
            &world.secrets(),
            KeyOwner::Host,
        )
        .expect("the first start's selection");
        assert_eq!(opened.kind, StoreKind::Platform);
    }
    assert_eq!(recorded(&world), Some(StoreKind::Platform));
    let state = world.host.paths().state_root().to_path_buf();
    let (state_before, home_before) = (tree_of(&state), tree_of(&world.home));
    let done = world.kr(&["host", "startup", "--set", "service", "--boot"], &[]);
    assert!(
        !done.success,
        "a keyring host has no boot start: {}",
        done.said
    );
    // The refusal comes before anything is made: not a lock, not a folder, not a file.
    assert_eq!(
        tree_of(&state),
        state_before,
        "nothing was made in the state root: {}",
        done.said
    );
    assert_eq!(
        tree_of(&world.home),
        home_before,
        "nothing was written in the home"
    );
    assert!(world.unit().is_none(), "no unit was written");
    assert!(world.calls().is_empty(), "no outside tool was started");
}

#[test]
fn a_host_whose_first_start_chose_the_directory_gets_the_install_section_and_one_enable() {
    let world = World::new();
    let _daemon = world.first_start();
    // Where this machine's first start found a keyring, the boot start is refused, as the case above
    // shows, and this one stands down with a notice.
    if !chose_the_directory(&world) {
        return;
    }
    let plain = world.kr(&["host", "startup", "--set", "service"], &[]);
    assert!(plain.success, "{}", plain.said);
    let (name, before) = world.unit().expect("the plain unit");
    assert!(!before.contains("[Install]"));
    let boot = world.kr(&["host", "startup", "--set", "service", "--boot"], &[]);
    assert!(boot.success, "the boot choice is made: {}", boot.said);
    let (_, after) = world.unit().expect("the boot unit");
    assert_eq!(
        after,
        format!("{before}{BOOT_SECTION}"),
        "the boot unit is the plain one and the fixed section"
    );
    assert_eq!(
        world.called(&format!("systemctl enable {name}")),
        1,
        "one enable, by the unit's own name: {:?}",
        world.calls()
    );
}

#[test]
fn the_unit_tells_the_manager_to_end_the_daemon_alone() {
    let world = World::new();
    let done = world.kr(&["host", "startup", "--set", "service"], &[]);
    assert!(done.success, "{}", done.said);
    let (_, unit) = world.unit().expect("the unit");
    let service = unit.split("[Service]\n").nth(1).expect("a service section");
    assert_eq!(
        service
            .lines()
            .filter(|line| *line == "KillMode=process")
            .count(),
        1,
        "the service section tells the manager to end the daemon alone, which keeps a worker in the unit's own control group running: {unit}"
    );
    assert!(!unit.contains("KillMode=control-group"), "{unit}");
}

/// The line that ends the daemon alone when the unit stops, which no release before this one wrote.
const KILL_MODE_LINE: &str = "KillMode=process\n";

/// The text that a release before this one wrote for the unit that this release wrote.
fn the_text_an_earlier_release_wrote(unit: &str) -> String {
    let earlier = unit.replacen(KILL_MODE_LINE, "", 1);
    assert_ne!(earlier, unit, "this release's unit holds the line: {unit}");
    earlier
}

/// Leaves the unit's file holding `file` and its record holding `record`, as they stand after an
/// update from the release that wrote them, through the owner-only writer that kr itself uses.
/// Returns the file's path and the record's.
fn leave(world: &World, file: &str, record: &str) -> (PathBuf, PathBuf) {
    let environment = world.host.environment();
    let (name, _) = world.unit().expect("the unit");
    let unit = world.units.join(name);
    let mut recorded = kr_cli::service_manager::Record::read(&environment)
        .expect("the record can be read")
        .expect("there is a record");
    record.clone_into(&mut recorded.contents);
    let path = environment
        .state_dir()
        .join(kr_cli::service_manager::RECORD_FILE);
    kr_ipc::paths::write_owner_only_file(&unit, file.as_bytes()).expect("the unit's file");
    kr_ipc::paths::write_owner_only_file(
        &path,
        &serde_json::to_vec_pretty(&recorded).expect("the record's text"),
    )
    .expect("the record's file");
    (unit, path)
}

/// `kr new` for an invisible, headless session, which asks the service manager to start the
/// daemon where none answers.
fn new_session(world: &World) -> Done {
    let folder = world.host.root().display().to_string();
    world.kr(
        &[
            "--json",
            "new",
            "--shell-mode",
            "native_compat",
            "--invisible",
            "--headless",
            "--cwd",
            &folder,
            "--shell",
            "/bin/sh",
            "--startup",
            "interactive",
        ],
        &[],
    )
}

/// A command's words with every run of white space as one space, so that where its output wraps
/// does not matter.
fn words(said: &str) -> String {
    said.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn the_inspection_names_an_earlier_releases_unit_and_says_what_a_stop_of_the_daemon_does() {
    let world = World::new();
    let chosen = world.kr(&["host", "startup", "--set", "service"], &[]);
    assert!(chosen.success, "{}", chosen.said);
    let (_, this_release) = world.unit().expect("the unit");
    let earlier = the_text_an_earlier_release_wrote(&this_release);
    leave(&world, &earlier, &earlier);

    let told = words(&world.kr(&["host", "startup"], &[]).said);
    for said in [
        "is an earlier release's",
        "when the daemon stops",
        "the sessions end with it",
        "kr host startup --set service",
    ] {
        assert!(told.contains(said), "the inspection says {said:?}: {told}");
    }
    let json = world.kr(&["host", "startup", "--json"], &[]);
    assert!(
        json.said
            .replace([' ', '\n'], "")
            .contains("\"state\":\"earlier\""),
        "{}",
        json.said
    );
}

#[test]
fn an_earlier_releases_unit_starts_the_daemon_and_nothing_is_written_at_the_start() {
    let world = World::new();
    let chosen = world.kr(&["host", "startup", "--set", "service"], &[]);
    assert!(chosen.success, "{}", chosen.said);
    let (_, this_release) = world.unit().expect("the unit");
    let earlier = the_text_an_earlier_release_wrote(&this_release);
    let (unit, record) = leave(&world, &earlier, &earlier);
    let unit_before = fs::read(&unit).expect("the unit");
    let record_before = fs::read(&record).expect("the record");
    let reloads = world.called("systemctl daemon-reload");

    let started = new_session(&world);
    // The stand-in manager answers a start with a failure: the one request is what the case sees.
    assert_eq!(
        world.called("systemctl start"),
        1,
        "the manager is asked for one start: {:?} {}",
        world.calls(),
        started.said
    );
    assert!(
        !started.said.contains("HOST_NOT_CONFIGURED"),
        "the unit does not refuse the start: {}",
        started.said
    );
    assert_eq!(
        fs::read(&unit).expect("the unit"),
        unit_before,
        "the unit is as it was"
    );
    assert_eq!(
        fs::read(&record).expect("the record"),
        record_before,
        "and so is its record"
    );
    assert_eq!(
        world.called("systemctl daemon-reload"),
        reloads,
        "nothing is loaded again"
    );
}

#[test]
fn one_changed_byte_in_an_earlier_releases_unit_is_changed_and_nothing_is_asked_of_the_manager() {
    let world = World::new();
    let chosen = world.kr(&["host", "startup", "--set", "service"], &[]);
    assert!(chosen.success, "{}", chosen.said);
    let (_, this_release) = world.unit().expect("the unit");
    let earlier = the_text_an_earlier_release_wrote(&this_release);
    // One byte of a comment line, which no manager reads: the file is the record's but for it.
    let edited = earlier.replacen("# The KalaReach", "# the KalaReach", 1);
    assert_ne!(edited, earlier);
    assert_eq!(edited.len(), earlier.len());
    let (unit, record) = leave(&world, &edited, &earlier);
    let record_before = fs::read(&record).expect("the record");
    let calls = world.calls();

    let started = new_session(&world);
    assert_eq!(
        world.calls(),
        calls,
        "the manager is asked nothing: {}",
        started.said
    );
    assert!(
        started.said.contains("HOST_NOT_CONFIGURED"),
        "the start is refused as a setup that is wrong: {}",
        started.said
    );
    let json = world.kr(&["host", "startup", "--json"], &[]);
    assert!(
        json.said
            .replace([' ', '\n'], "")
            .contains("\"state\":\"changed\""),
        "{}",
        json.said
    );

    let written = world.kr(&["host", "startup", "--set", "service"], &[]);
    assert!(!written.success, "{}", written.said);
    assert_eq!(
        fs::read(&unit).expect("the unit"),
        edited.as_bytes(),
        "the changed file is left as it was"
    );
    assert_eq!(
        fs::read(&record).expect("the record"),
        record_before,
        "and so is the record"
    );
}

#[test]
fn an_earlier_releases_unit_for_another_program_is_outdated_and_refused_in_true_words() {
    let world = World::new();
    let chosen = world.kr(&["host", "startup", "--set", "service"], &[]);
    assert!(chosen.success, "{}", chosen.said);
    let (_, this_release) = world.unit().expect("the unit");
    let earlier = the_text_an_earlier_release_wrote(&this_release);
    let program = fs::canonicalize(env!("CARGO_BIN_EXE_kr"))
        .expect("the program")
        .with_file_name("kr-controller");
    let another = earlier.replace(&program.display().to_string(), "/opt/another/kr-controller");
    assert_ne!(another, earlier, "the unit names the program: {earlier}");
    leave(&world, &another, &another);
    let calls = world.calls();

    let started = new_session(&world);
    assert_eq!(
        world.calls(),
        calls,
        "the manager is asked nothing: {}",
        started.said
    );
    assert!(
        started.said.contains("HOST_NOT_CONFIGURED"),
        "{}",
        started.said
    );
    let said = words(&started.said);
    assert!(
        said.contains("is unchanged since kr wrote it")
            && said.contains("would write it differently")
            && said.contains("kr host startup --set service to write it again"),
        "the words say what is true of an unchanged unit: {said}"
    );
    let json = world.kr(&["host", "startup", "--json"], &[]);
    assert!(
        json.said
            .replace([' ', '\n'], "")
            .contains("\"state\":\"outdated\""),
        "{}",
        json.said
    );
}

#[test]
fn an_earlier_releases_boot_unit_is_outdated_not_an_earlier_releases_unit() {
    let world = World::new();
    let _daemon = world.first_start();
    if !chose_the_directory(&world) {
        return;
    }
    let boot = world.kr(&["host", "startup", "--set", "service", "--boot"], &[]);
    assert!(boot.success, "{}", boot.said);
    let (_, this_release) = world.unit().expect("the boot unit");
    let earlier = the_text_an_earlier_release_wrote(&this_release);
    assert!(earlier.ends_with(BOOT_SECTION), "{earlier}");
    leave(&world, &earlier, &earlier);

    let json = world
        .kr(&["host", "startup", "--json"], &[])
        .said
        .replace([' ', '\n'], "");
    assert!(json.contains("\"boot\":true"), "{json}");
    assert!(json.contains("\"state\":\"outdated\""), "{json}");
}

#[test]
fn setting_the_service_start_writes_this_releases_text_over_an_earlier_releases_unit() {
    let world = World::new();
    let chosen = world.kr(&["host", "startup", "--set", "service"], &[]);
    assert!(chosen.success, "{}", chosen.said);
    let (_, this_release) = world.unit().expect("the unit");
    let earlier = the_text_an_earlier_release_wrote(&this_release);
    let (unit, _) = leave(&world, &earlier, &earlier);

    let written = world.kr(&["host", "startup", "--set", "service"], &[]);
    assert!(written.success, "{}", written.said);
    assert_eq!(
        fs::read_to_string(&unit).expect("the unit"),
        this_release,
        "this release's text is written"
    );
    let environment = world.host.environment();
    let recorded = kr_cli::service_manager::Record::read(&environment)
        .expect("the record can be read")
        .expect("there is a record");
    assert_eq!(recorded.contents, this_release, "and recorded");
    let json = world.kr(&["host", "startup", "--json"], &[]);
    assert!(
        json.said
            .replace([' ', '\n'], "")
            .contains("\"state\":\"matches\""),
        "{}",
        json.said
    );
}

#[test]
fn doctor_names_an_earlier_releases_unit_and_says_what_a_stop_of_the_daemon_does() {
    let world = World::new();
    let _daemon = world.first_start();
    let chosen = world.kr(&["host", "startup", "--set", "service"], &[]);
    assert!(chosen.success, "{}", chosen.said);
    let (_, this_release) = world.unit().expect("the unit");
    let earlier = the_text_an_earlier_release_wrote(&this_release);
    leave(&world, &earlier, &earlier);

    let doctor = words(&world.kr(&["doctor"], &[]).said);
    for said in [
        "an earlier release wrote",
        "when the daemon stops",
        "the sessions end with it",
        "kr host startup --set service",
    ] {
        assert!(doctor.contains(said), "doctor says {said:?}: {doctor}");
    }
}

#[test]
fn a_restart_refuses_an_earlier_releases_unit_before_it_stops_anything() {
    let world = World::new();
    let _daemon = world.first_start();
    let chosen = world.kr(&["host", "startup", "--set", "service"], &[]);
    assert!(chosen.success, "{}", chosen.said);
    let (_, this_release) = world.unit().expect("the unit");
    let earlier = the_text_an_earlier_release_wrote(&this_release);
    leave(&world, &earlier, &earlier);

    let restarted = world.kr(&["host", "restart"], &[]);
    let said = words(&restarted.said);
    assert!(!restarted.success, "{said}");
    for part in [
        "an earlier release's",
        "Nothing was stopped",
        "kr host startup --set service",
    ] {
        assert!(said.contains(part), "the refusal says {part:?}: {said}");
    }
    assert!(
        words(&world.kr(&["doctor"], &[]).said).contains("an earlier release wrote"),
        "the daemon still answers"
    );
}

#[test]
fn the_unit_holds_only_fixed_words_and_the_programs_stable_path() {
    let world = World::new();
    let _daemon = world.first_start();
    if !chose_the_directory(&world) {
        return;
    }
    let plain = world.kr(&["host", "startup", "--set", "service"], &[]);
    assert!(plain.success, "{}", plain.said);
    let (_, before) = world.unit().expect("the plain unit");
    // Words that a person's environment offers are not taken into the unit.
    let poisoned = [
        ("KR_BOOT_TARGET", "evil.target"),
        ("WANTED_BY", "evil.target"),
        ("SYSTEMD_WANTED_BY", "evil.target"),
        ("DEFAULT_TARGET", "evil.target"),
    ];
    let boot = world.kr(
        &["host", "startup", "--set", "service", "--boot"],
        &poisoned,
    );
    assert!(boot.success, "{}", boot.said);
    let (_, after) = world.unit().expect("the boot unit");
    assert_eq!(after, format!("{before}{BOOT_SECTION}"));
    assert!(!after.contains("evil"));
    assert!(after.ends_with("[Install]\nWantedBy=default.target\n"));
    let program = fs::canonicalize(env!("CARGO_BIN_EXE_kr"))
        .expect("the program")
        .with_file_name("kr-controller");
    assert!(
        after.contains(&format!("\":{}\"", program.display())),
        "the daemon is named by its stable path: {after}"
    );
}

#[test]
fn boot_is_refused_for_root_for_a_keyring_and_off_linux_before_anything_is_written() {
    assert!(boot_refusal(0, true, Keys::Directory).is_some(), "root");
    assert!(
        boot_refusal(1000, true, Keys::Keyring).is_some(),
        "a keyring"
    );
    assert!(
        boot_refusal(1000, true, Keys::NotChosen).is_some(),
        "no record"
    );
    assert!(
        boot_refusal(1000, true, Keys::Unreadable).is_some(),
        "a damaged record"
    );
    assert!(
        boot_refusal(1000, false, Keys::Directory).is_some(),
        "not Linux"
    );
    assert!(
        boot_refusal(1000, true, Keys::Directory).is_none(),
        "an own user on the directory store may choose it"
    );
}

#[test]
fn the_boot_choice_goes_only_with_the_service_start() {
    let world = World::new();
    let alone = world.kr(&["host", "startup", "--boot"], &[]);
    assert!(!alone.success, "{}", alone.said);
    let standalone = world.kr(&["host", "startup", "--set", "standalone", "--boot"], &[]);
    assert!(!standalone.success, "{}", standalone.said);
    assert!(world.unit().is_none());
    assert!(world.calls().is_empty());
}

#[test]
fn clear_takes_the_enable_back_while_the_unit_stands() {
    let world = World::new();
    let _daemon = world.first_start();
    if !chose_the_directory(&world) {
        return;
    }
    let boot = world.kr(&["host", "startup", "--set", "service", "--boot"], &[]);
    assert!(boot.success, "{}", boot.said);
    let (name, _) = world.unit().expect("the boot unit");
    let link = world.units.join("default.target.wants").join(&name);
    assert!(
        link.symlink_metadata().is_ok(),
        "the enable made its link: {:?}",
        world.calls()
    );
    let reloads = world.called("systemctl daemon-reload");
    let cleared = world.kr(&["host", "startup", "--clear"], &[]);
    assert!(cleared.success, "{}", cleared.said);
    assert!(
        link.symlink_metadata().is_err(),
        "the enable is taken back: the link it made is removed"
    );
    assert_eq!(
        world.called("systemctl disable"),
        0,
        "the manager's own disable is never asked: {:?}",
        world.calls()
    );
    assert!(
        world.called("systemctl daemon-reload") > reloads,
        "the manager is told to read its units again"
    );
    assert!(world.unit().is_none(), "the unit is removed afterwards");
}

#[test]
fn a_boot_unit_is_flagged_where_the_keys_record_no_longer_names_the_directory() {
    let world = World::new();
    // A first start that finds no keyring chooses the directory, as the library's own selection
    // does, with the stand-in keyring closed for the length of the call.
    {
        let _closed = Switch::take("kalareach-host-login-case");
        let opened = open_store(
            "kalareach-host-login-case",
            &world.secrets(),
            KeyOwner::Host,
        )
        .expect("the first start's selection");
        assert_eq!(opened.kind, StoreKind::FileFallback);
    }
    let boot = world.kr(&["host", "startup", "--set", "service", "--boot"], &[]);
    assert!(boot.success, "{}", boot.said);
    let compact = |text: &str| text.replace([' ', '\n'], "");
    let before = world.kr(&["host", "startup", "--json"], &[]);
    assert!(
        compact(&before.said).contains("\"boot_keys_moved\":false"),
        "the keys are where the unit expects them: {}",
        before.said
    );
    // A later first start chose the keyring, after the secrets folder was removed.
    fs::remove_dir_all(world.secrets()).expect("the secrets folder goes");
    {
        let switch = Switch::take("kalareach-host-login-case");
        let _open = switch.opens();
        let opened = open_store(
            "kalareach-host-login-case",
            &world.secrets(),
            KeyOwner::Host,
        )
        .expect("the later selection");
        assert_eq!(opened.kind, StoreKind::Platform);
    }
    let after = world.kr(&["host", "startup", "--json"], &[]);
    assert!(
        compact(&after.said).contains("\"boot_keys_moved\":true"),
        "the inspection flags a boot unit whose keys moved: {}",
        after.said
    );
    let told = world.kr(&["host", "startup"], &[]);
    assert!(
        told.said
            .contains("no longer names the owner-only directory"),
        "{}",
        told.said
    );
}

#[test]
fn the_inspection_reports_what_the_manager_says_of_the_enable_not_what_the_record_holds() {
    let world = World::new();
    let _daemon = world.first_start();
    if !chose_the_directory(&world) {
        return;
    }
    let boot = world.kr(&["host", "startup", "--set", "service", "--boot"], &[]);
    assert!(boot.success, "{}", boot.said);
    let (name, _) = world.unit().expect("the boot unit");
    let compact = |text: &str| text.replace([' ', '\n'], "");
    let shown = world.kr(&["host", "startup", "--json"], &[]);
    assert!(
        compact(&shown.said).contains("\"boot_enabled\":true"),
        "the manager says the unit is enabled: {}",
        shown.said
    );
    assert!(
        compact(&shown.said).contains("\"manager\":true"),
        "the command says that a user manager answers: {}",
        shown.said
    );
    // An enable that failed or was ended: the record still has the choice, and the manager does
    // not say that the unit is enabled.
    fs::remove_file(world.units.join("default.target.wants").join(&name)).expect("no link");
    let json = world.kr(&["host", "startup", "--json"], &[]);
    assert!(
        compact(&json.said).contains("\"boot_enabled\":false"),
        "the inspection asks the manager and finds the unit not enabled: {}",
        json.said
    );
    let told = world.kr(&["host", "startup"], &[]);
    assert!(
        told.said.contains("does not say that the unit is enabled")
            && told.said.contains("kr host startup --set service --boot"),
        "the words say what is true and the command that repairs it: {}",
        told.said
    );
    assert!(
        world.called("systemctl is-enabled") >= 2,
        "{:?}",
        world.calls()
    );
}

#[test]
fn a_boot_unit_whose_key_record_cannot_be_read_is_never_flagged_as_moved() {
    let world = World::new();
    {
        let _closed = Switch::take("kalareach-host-login-case");
        let opened = open_store(
            "kalareach-host-login-case",
            &world.secrets(),
            KeyOwner::Host,
        )
        .expect("the first start's selection");
        assert_eq!(opened.kind, StoreKind::FileFallback);
    }
    let boot = world.kr(&["host", "startup", "--set", "service", "--boot"], &[]);
    assert!(boot.success, "{}", boot.said);
    let compact = |text: &str| text.replace([' ', '\n'], "");
    // The record of where the keys are holds a name that is none of the stores' now: it cannot be
    // read, and that says nothing of a move.
    fs::write(world.secrets().join(".store-kind"), "damaged\n").expect("a damaged record");
    let after = world.kr(&["host", "startup", "--json"], &[]);
    let said = compact(&after.said);
    assert!(
        said.contains("\"keys\":\"unreadable\""),
        "the record cannot be read: {}",
        after.said
    );
    assert!(
        said.contains("\"boot_keys_moved\":false"),
        "a record that could not be read is not a move: {}",
        after.said
    );
}

#[test]
fn a_manager_that_was_asked_and_gave_no_answer_in_time_is_null_with_the_reason_and_never_false() {
    let world = World::new();
    // The directory branch: a first start that finds no keyring chooses the directory, as the
    // library's own selection does, with the stand-in keyring closed for the length of the call.
    {
        let _closed = Switch::take("kalareach-host-login-case");
        let opened = open_store(
            "kalareach-host-login-case",
            &world.secrets(),
            KeyOwner::Host,
        )
        .expect("the first start's selection");
        assert_eq!(opened.kind, StoreKind::FileFallback);
    }
    let compact = |text: &str| text.replace([' ', '\n'], "");
    // The manager answers: the member is true, and no reason stands beside it.
    let answered = world.kr(&["host", "startup", "--json"], &[]);
    let said = compact(&answered.said);
    assert!(said.contains("\"manager\":true"), "{}", answered.said);
    assert!(
        said.contains("\"manager_unread\":null"),
        "{}",
        answered.said
    );
    // The tool is asked and does not answer within its bound: null, with the reason beside it. The
    // stand-in waits on the named pipe, which the case lets go of when it ends.
    let mut make = Command::new("/usr/bin/mkfifo");
    make.arg(world.gate());
    let made = world.bounded(make);
    assert!(made.success, "a named pipe is made: {}", made.said);
    let _release = Release(world.gate());
    fs::write(world.unanswered(), "").expect("the marker");
    let silent = world.kr(&["host", "startup", "--json"], &[]);
    let said = compact(&silent.said);
    assert!(
        said.contains("\"manager\":null"),
        "a tool that gave no answer is not \"no manager\": {}",
        silent.said
    );
    assert!(
        said.contains("\"manager_unread\":\"") && said.contains("didnotanswerwithin"),
        "the reason stands beside the null: {}",
        silent.said
    );
    // The keyring branch, which no machine's own first start is needed for: the boot choice is not
    // offered, the tool is not asked, and the member is null with no reason beside it.
    fs::remove_dir_all(world.secrets()).expect("the secrets folder goes");
    {
        let switch = Switch::take("kalareach-host-login-case");
        let _open = switch.opens();
        let opened = open_store(
            "kalareach-host-login-case",
            &world.secrets(),
            KeyOwner::Host,
        )
        .expect("the later selection");
        assert_eq!(opened.kind, StoreKind::Platform);
    }
    let asked = world.calls();
    let keyring = world.kr(&["host", "startup", "--json"], &[]);
    let said = compact(&keyring.said);
    assert!(
        said.contains("\"keys\":\"keyring\"") && said.contains("\"offered\":false"),
        "a keyring host is not offered the boot choice: {}",
        keyring.said
    );
    assert!(
        said.contains("\"manager\":null") && said.contains("\"manager_unread\":null"),
        "a tool that was not asked has no answer and no reason: {}",
        keyring.said
    );
    assert_eq!(
        world.calls(),
        asked,
        "no service manager tool is run where the choice is not offered"
    );
}

#[test]
fn a_manager_tool_that_cannot_be_started_for_another_reason_than_not_found_is_null_with_the_reason()
{
    let world = World::new();
    {
        let _closed = Switch::take("kalareach-host-login-case");
        let opened = open_store(
            "kalareach-host-login-case",
            &world.secrets(),
            KeyOwner::Host,
        )
        .expect("the first start's selection");
        assert_eq!(opened.kind, StoreKind::FileFallback);
    }
    let compact = |text: &str| text.replace([' ', '\n'], "");
    // The tool is there and its file has no right to run: that is no 'program is not installed'.
    fs::set_permissions(
        world.tools.join("systemctl"),
        fs::Permissions::from_mode(0o644),
    )
    .expect("a mode");
    let json = world.kr(&["host", "startup", "--json"], &[]);
    let said = compact(&json.said);
    assert!(
        said.contains("\"manager\":null"),
        "a tool that could not be started is not \"no manager\": {}",
        json.said
    );
    assert!(
        said.contains("\"manager_unread\":\"") && said.contains("couldnotberun"),
        "the reason stands beside the null: {}",
        json.said
    );
}

#[test]
fn the_inspection_of_a_manager_that_gives_no_answer_says_null_with_the_reason_and_never_false() {
    let world = World::new();
    let _daemon = world.first_start();
    if !chose_the_directory(&world) {
        return;
    }
    let boot = world.kr(&["host", "startup", "--set", "service", "--boot"], &[]);
    assert!(boot.success, "{}", boot.said);
    fs::write(world.unasked(), "").expect("the marker");
    let compact = |text: &str| text.replace([' ', '\n'], "");
    let json = world.kr(&["host", "startup", "--json"], &[]);
    let said = compact(&json.said);
    assert!(
        said.contains("\"boot_enabled\":null"),
        "a manager that did not answer is not \"not enabled\": {}",
        json.said
    );
    assert!(
        !said.contains("\"boot_enabled_unread\":null")
            && said.contains("\"boot_enabled_unread\":\""),
        "the reason stands beside the member: {}",
        json.said
    );
    let told = world.kr(&["host", "startup"], &[]);
    assert!(
        told.said
            .contains("could not read whether the host starts at boot"),
        "the plain words say that it could not read: {}",
        told.said
    );
    // The manager answers again: the member is a plain boolean, and the reason is null.
    fs::remove_file(world.unasked()).expect("the marker goes");
    let again = compact(&world.kr(&["host", "startup", "--json"], &[]).said);
    assert!(
        again.contains("\"boot_enabled\":true") && again.contains("\"boot_enabled_unread\":null"),
        "{again}"
    );
}

#[test]
fn clear_leaves_a_link_of_the_unit_that_it_did_not_record() {
    let world = World::new();
    let _daemon = world.first_start();
    if !chose_the_directory(&world) {
        return;
    }
    let boot = world.kr(&["host", "startup", "--set", "service", "--boot"], &[]);
    assert!(boot.success, "{}", boot.said);
    let (name, _) = world.unit().expect("the boot unit");
    // Another party added a link of the same unit under another target.
    let other = world.units.join("other.target.wants");
    fs::create_dir_all(&other).expect("a folder of links");
    symlink(world.units.join(&name), other.join(&name)).expect("a second link");
    let cleared = world.kr(&["host", "startup", "--clear"], &[]);
    assert!(
        cleared.said.contains("of the unit stays") && cleared.said.contains("other.target.wants"),
        "the clear names the link that it leaves: {}",
        cleared.said
    );
    assert!(
        other.join(&name).symlink_metadata().is_ok(),
        "a link that was not recorded is left: {}",
        cleared.said
    );
    assert!(cleared.success, "{}", cleared.said);
    assert!(
        world
            .units
            .join("default.target.wants")
            .join(&name)
            .symlink_metadata()
            .is_err(),
        "the link that the enable made is removed"
    );
    assert_eq!(world.called("systemctl disable"), 0);
}

#[test]
fn a_link_that_was_there_before_the_enable_is_not_recorded_and_stays() {
    let world = World::new();
    let _daemon = world.first_start();
    if !chose_the_directory(&world) {
        return;
    }
    let plain = world.kr(&["host", "startup", "--set", "service"], &[]);
    assert!(plain.success, "{}", plain.said);
    let (name, _) = world.unit().expect("the unit");
    let wants = world.units.join("default.target.wants");
    fs::create_dir_all(&wants).expect("a folder of links");
    symlink(world.units.join(&name), wants.join(&name)).expect("a link made before");
    let boot = world.kr(&["host", "startup", "--set", "service", "--boot"], &[]);
    assert!(boot.success, "{}", boot.said);
    let cleared = world.kr(&["host", "startup", "--clear"], &[]);
    assert!(
        wants.join(&name).symlink_metadata().is_ok(),
        "a link that was there before the enable stays: {}",
        cleared.said
    );
    assert!(cleared.success, "{}", cleared.said);
}

#[test]
fn a_link_record_that_does_not_fit_removes_nothing_and_is_deleted() {
    let world = World::new();
    let _daemon = world.first_start();
    if !chose_the_directory(&world) {
        return;
    }
    let boot = world.kr(&["host", "startup", "--set", "service", "--boot"], &[]);
    assert!(boot.success, "{}", boot.said);
    let (name, _) = world.unit().expect("the boot unit");
    // The recorded path is no link to the unit's file any more: it points elsewhere.
    let link = world.units.join("default.target.wants").join(&name);
    fs::remove_file(&link).expect("the link goes");
    symlink(world.home.join("elsewhere"), &link).expect("a link to another file");
    let record = world
        .host
        .environment()
        .state_dir()
        .join("controller-service-link.json");
    assert!(record.exists(), "the enable's link was recorded");
    let cleared = world.kr(&["host", "startup", "--clear"], &[]);
    assert!(
        link.symlink_metadata().is_ok(),
        "nothing is removed by a record that does not fit: {}",
        cleared.said
    );
    assert!(cleared.success, "{}", cleared.said);
    assert!(!record.exists(), "the record that did not fit is deleted");
    assert!(cleared.said.contains("did not fit"), "{}", cleared.said);
}

/// Records that the first start of the case's host chose the owner-only directory, as the
/// library's own selection does where no keyring answers, with no daemon running.
fn the_first_start_chose_the_directory(world: &World) {
    let _closed = Switch::take("kalareach-host-login-case");
    let opened = open_store(
        "kalareach-host-login-case",
        &world.secrets(),
        KeyOwner::Host,
    )
    .expect("the first start's selection");
    assert_eq!(opened.kind, StoreKind::FileFallback);
}

/// A host whose first start chose the owner-only directory, with no daemon running, and the boot
/// unit installed: the unit's file name.
fn boot_unit_without_a_daemon(world: &World) -> String {
    the_first_start_chose_the_directory(world);
    let boot = world.kr(&["host", "startup", "--set", "service", "--boot"], &[]);
    assert!(boot.success, "{}", boot.said);
    world.unit().expect("the boot unit").0
}

#[test]
fn a_link_record_that_fits_again_after_a_rollback_is_deleted_at_the_installation() {
    let world = World::new();
    let name = boot_unit_without_a_daemon(&world);
    let state = world.host.environment().state_dir().to_path_buf();
    let record = state.join("controller-service-link.json");
    assert!(record.exists(), "the enable's link was recorded");
    // A rollback removes the unit's record; then another party makes a link at the same path.
    fs::remove_file(state.join("controller-service.json")).expect("the unit's record goes");
    let link = world.units.join("default.target.wants").join(&name);
    fs::remove_file(&link).expect("the link goes");
    symlink(world.units.join(&name), &link).expect("a link of the case's own");
    let again = world.kr(&["host", "startup", "--set", "service", "--boot"], &[]);
    assert!(again.success, "{}", again.said);
    assert!(
        !record.exists(),
        "the old record is deleted before it can count again: {}",
        again.said
    );
    assert!(
        again.said.contains("no record of the unit"),
        "the installation says so: {}",
        again.said
    );
    let cleared = world.kr(&["host", "startup", "--clear"], &[]);
    assert!(cleared.success, "{}", cleared.said);
    assert!(
        link.symlink_metadata().is_ok(),
        "the link that the case made stays: {}",
        cleared.said
    );
}

#[test]
fn a_link_that_cannot_be_recorded_is_removed_again_and_the_command_fails() {
    let world = World::new();
    the_first_start_chose_the_directory(&world);
    let plain = world.kr(&["host", "startup", "--set", "service"], &[]);
    assert!(plain.success, "{}", plain.said);
    let (name, _) = world.unit().expect("the unit");
    // The record cannot be written: a folder stands where its file goes.
    let record = world
        .host
        .environment()
        .state_dir()
        .join("controller-service-link.json");
    fs::create_dir(&record).expect("a folder in the record's place");
    let boot = world.kr(&["host", "startup", "--set", "service", "--boot"], &[]);
    assert!(
        !boot.success && boot.said.contains("removed it again"),
        "the command fails and says that it took the link back: {}",
        boot.said
    );
    let link = world.units.join("default.target.wants").join(&name);
    assert!(
        link.symlink_metadata().is_err(),
        "no link stands afterwards: {}",
        boot.said
    );
    assert_eq!(
        world.called("systemctl enable"),
        1,
        "the enable was made and taken back: {:?}",
        world.calls()
    );
}

#[test]
fn a_relative_link_that_leads_to_the_unit_is_taken_back_from_another_folder() {
    let world = World::new();
    let name = boot_unit_without_a_daemon(&world);
    let link = world.units.join("default.target.wants").join(&name);
    // The same link with a relative target: it leads from the link's own folder.
    fs::remove_file(&link).expect("the link goes");
    symlink(format!("../{name}"), &link).expect("a relative link");
    let cleared = world.kr_from(world.host.root(), &["host", "startup", "--clear"], &[]);
    assert!(cleared.success, "{}", cleared.said);
    assert!(
        link.symlink_metadata().is_err(),
        "the recorded link fits and is removed: {}",
        cleared.said
    );
    assert!(!cleared.said.contains("did not fit"), "{}", cleared.said);
}

#[test]
fn a_relative_link_to_another_file_is_left_though_the_unit_stands_in_the_current_folder() {
    let world = World::new();
    let name = boot_unit_without_a_daemon(&world);
    let link = world.units.join("default.target.wants").join(&name);
    // From the link's folder these words lead to a file that is not there; from the unit's own
    // folder, where the command runs, they name the unit.
    fs::remove_file(&link).expect("the link goes");
    symlink(&name, &link).expect("a relative link");
    let cleared = world.kr_from(&world.units, &["host", "startup", "--clear"], &[]);
    assert!(cleared.success, "{}", cleared.said);
    assert!(
        link.symlink_metadata().is_ok() && cleared.said.contains("did not fit"),
        "a link that leads elsewhere does not fit and is left: {}",
        cleared.said
    );
}

#[test]
fn an_enable_that_ends_well_but_leaves_the_unit_not_enabled_is_no_success() {
    let world = World::new();
    the_first_start_chose_the_directory(&world);
    // The manager takes the enable call and ends it with success, and then says that the unit is
    // not enabled.
    fs::write(world.not_enabled(), "").expect("the marker");
    let boot = world.kr(&["host", "startup", "--set", "service", "--boot"], &[]);
    assert!(
        !boot.success && boot.said.contains("does not show it as enabled"),
        "the command fails and says what is true: {}",
        boot.said
    );
    assert!(
        world.called("systemctl is-enabled") >= 1,
        "the manager's own answer was read: {:?}",
        world.calls()
    );
    let (name, _) = world.unit().expect("the unit stays");
    let link = world.units.join("default.target.wants").join(&name);
    assert!(
        link.symlink_metadata().is_ok(),
        "the link stands as it is: {}",
        boot.said
    );
    // The next run sees the true state: the manager says enabled, and the same command succeeds.
    fs::remove_file(world.not_enabled()).expect("the marker goes");
    let again = world.kr(&["host", "startup", "--set", "service", "--boot"], &[]);
    assert!(again.success, "{}", again.said);
}

#[test]
fn clear_disables_only_what_the_record_holds() {
    // A plain definition: nothing was enabled, so nothing is taken back.
    let world = World::new();
    let plain = world.kr(&["host", "startup", "--set", "service"], &[]);
    assert!(plain.success, "{}", plain.said);
    let cleared = world.kr(&["host", "startup", "--clear"], &[]);
    assert!(cleared.success, "{}", cleared.said);
    assert_eq!(world.called("systemctl disable"), 0, "{:?}", world.calls());
    assert!(world.unit().is_none());

    // A boot definition that someone changed since kr wrote it: it is no longer kr's, and its
    // enable stays as it is.
    let world = World::new();
    let _daemon = world.first_start();
    if !chose_the_directory(&world) {
        return;
    }
    let boot = world.kr(&["host", "startup", "--set", "service", "--boot"], &[]);
    assert!(boot.success, "{}", boot.said);
    let (name, text) = world.unit().expect("the boot unit");
    fs::write(
        world.units.join(&name),
        format!("{text}# changed by hand\n"),
    )
    .expect("a change");
    let cleared = world.kr(&["host", "startup", "--clear"], &[]);
    assert!(
        world
            .units
            .join("default.target.wants")
            .join(&name)
            .symlink_metadata()
            .is_ok(),
        "its enable stays as it is: {}",
        cleared.said
    );
    assert!(cleared.success, "{}", cleared.said);
    assert_eq!(world.called("systemctl disable"), 0, "{:?}", world.calls());
    assert!(world.units.join(&name).exists(), "the changed file is left");
}

#[test]
fn a_plain_choice_over_a_boot_unit_takes_the_enable_back_first() {
    let world = World::new();
    let _daemon = world.first_start();
    if !chose_the_directory(&world) {
        return;
    }
    let boot = world.kr(&["host", "startup", "--set", "service", "--boot"], &[]);
    assert!(boot.success, "{}", boot.said);
    let (name, _) = world.unit().expect("the boot unit");
    let plain = world.kr(&["host", "startup", "--set", "service"], &[]);
    assert!(plain.success, "{}", plain.said);
    let (_, text) = world.unit().expect("the plain unit");
    assert!(!text.contains("[Install]"));
    assert!(
        world
            .units
            .join("default.target.wants")
            .join(&name)
            .symlink_metadata()
            .is_err(),
        "the enable of the old unit is taken back: its link is removed"
    );
    assert_eq!(world.called("systemctl disable"), 0, "{:?}", world.calls());
}

#[test]
fn lingering_is_read_first_and_turned_on_without_sudo_and_recorded() {
    let world = World::new();
    let done = world.kr(&["host", "linger", "--enable"], &[]);
    // The forbidden call first: where the command asks the superuser's tool, the stand-in fails, and
    // the command's failure would otherwise be what the case reports.
    assert_eq!(
        world.called("sudo"),
        0,
        "no call used sudo: {:?}",
        world.calls()
    );
    assert!(done.success, "{}", done.said);
    let calls = world.calls();
    let number = uid();
    assert_eq!(
        calls.first().map(String::as_str),
        Some(format!("loginctl show-user {number} --property=Linger --value").as_str()),
        "the present value is read first: {calls:?}"
    );
    assert!(
        calls.contains(&format!("loginctl enable-linger {number}")),
        "{calls:?}"
    );
    assert_eq!(world.called("sudo"), 0, "no call used sudo: {calls:?}");
    assert!(world.marker().exists(), "the change is recorded");
    assert_eq!(
        fs::read_to_string(&world.linger).expect("a setting").trim(),
        "yes"
    );
}

#[test]
fn lingering_that_was_already_on_is_left_alone_and_not_recorded() {
    let world = World::new();
    fs::write(&world.linger, "yes\n").expect("the setting");
    // The login manager's file for the user stands there, as it does where lingering is on: a
    // command that took this lingering for its own could make its record from that file.
    fs::write(world.logind.join("kruser"), "").expect("the login manager's file");
    let done = world.kr(&["host", "linger", "--enable"], &[]);
    assert!(done.success, "{}", done.said);
    assert_eq!(
        world.called("loginctl enable-linger"),
        0,
        "{:?}",
        world.calls()
    );
    assert!(
        !world.marker().exists(),
        "a change kr did not make is not recorded"
    );
}

#[test]
fn a_refusal_by_the_system_changes_nothing_and_names_the_administrators_command() {
    let world = World::new();
    fs::write(&world.refuse, "").expect("the refusal");
    let done = world.kr(&["host", "linger", "--enable"], &[]);
    assert!(!done.success, "the system refused: {}", done.said);
    assert!(
        done.said
            .contains(&format!("sudo loginctl enable-linger {}", uid())),
        "the administrator's command is printed: {}",
        done.said
    );
    assert!(!world.marker().exists());
    assert_eq!(
        fs::read_to_string(&world.linger).expect("a setting").trim(),
        "no"
    );
    assert_eq!(world.called("sudo"), 0, "this command never runs sudo");
}

#[test]
fn disable_turns_off_only_what_this_command_turned_on() {
    // No record of this command's own change: nothing is changed and the plain command is shown.
    let world = World::new();
    fs::write(&world.linger, "yes\n").expect("the setting");
    let done = world.kr(&["host", "linger", "--disable"], &[]);
    assert!(done.success, "{}", done.said);
    assert_eq!(
        world.called("loginctl disable-linger"),
        0,
        "{:?}",
        world.calls()
    );
    assert_eq!(
        fs::read_to_string(&world.linger).expect("a setting").trim(),
        "yes"
    );
    assert!(
        done.said
            .contains(&format!("loginctl disable-linger {}", uid())),
        "{}",
        done.said
    );

    // After this command's own change: it is taken back and the record goes.
    let world = World::new();
    let on = world.kr(&["host", "linger", "--enable"], &[]);
    assert!(on.success, "{}", on.said);
    let off = world.kr(&["host", "linger", "--disable"], &[]);
    assert!(off.success, "{}", off.said);
    assert_eq!(
        world.called("loginctl disable-linger"),
        1,
        "{:?}",
        world.calls()
    );
    assert!(!world.marker().exists());
    assert_eq!(
        fs::read_to_string(&world.linger).expect("a setting").trim(),
        "no"
    );
}

#[test]
fn lingering_is_for_the_own_user_and_never_for_root() {
    let world = World::new();
    for flag in ["--enable", "--disable"] {
        let done = world.kr(
            &["host", "linger", flag],
            &[("KR_TESTING_ACCOUNT_NUMBER", "0")],
        );
        assert!(
            !done.success && done.said.contains("never as root"),
            "the command refuses root at its entry: {}",
            done.said
        );
    }
    assert!(world.calls().is_empty(), "no outside tool was started");
    assert!(!world.marker().exists(), "nothing was recorded");
    assert_eq!(
        fs::read_to_string(&world.linger).expect("a setting").trim(),
        "no"
    );
}

/// Every name under `root`, with its path below `root`, in order: what a command left there.
fn tree_of(root: &std::path::Path) -> Vec<String> {
    fn walk(dir: &std::path::Path, below: &str, found: &mut Vec<String>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = format!("{below}/{}", entry.file_name().to_string_lossy());
            found.push(name.clone());
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                walk(&entry.path(), &name, found);
            }
        }
    }
    let mut found = Vec::new();
    walk(root, "", &mut found);
    found.sort();
    found
}

#[test]
fn a_boot_choice_for_root_is_refused_before_an_environment_a_lock_or_a_file_is_made() {
    let world = World::new();
    let state = world.host.paths().state_root().to_path_buf();
    let (state_before, home_before) = (tree_of(&state), tree_of(&world.home));
    let done = world.kr(
        &["host", "startup", "--set", "service", "--boot"],
        &[("KR_TESTING_ACCOUNT_NUMBER", "0")],
    );
    assert_eq!(
        tree_of(&state),
        state_before,
        "no file, folder or lock was made in the state root: {}",
        done.said
    );
    assert_eq!(
        tree_of(&world.home),
        home_before,
        "nothing was written in the home"
    );
    assert!(
        !done.success && done.said.contains("never as root"),
        "the boot choice is refused for root: {}",
        done.said
    );
    assert!(world.calls().is_empty(), "no outside tool was started");
}

#[test]
fn the_login_item_and_the_power_setting_are_refused_for_root_before_any_write() {
    let world = World::new();
    let state = world.host.paths().state_root().to_path_buf();
    let (state_before, home_before) = (tree_of(&state), tree_of(&world.home));
    for arguments in [
        &["host", "login-item", "install"][..],
        &["host", "power", "--set", "mains_only"][..],
    ] {
        let done = world.kr(arguments, &[("KR_TESTING_ACCOUNT_NUMBER", "0")]);
        assert_eq!(
            tree_of(&state),
            state_before,
            "{arguments:?} wrote nothing in the state root: {}",
            done.said
        );
        assert_eq!(
            tree_of(&world.home),
            home_before,
            "{arguments:?} wrote nothing in the home"
        );
        assert!(
            !done.success && done.said.contains("never as root"),
            "{arguments:?} is refused for root: {}",
            done.said
        );
    }
    assert!(world.calls().is_empty(), "no outside tool was started");
}

/// What the case's stand-in login manager holds of the user's lingering.
fn setting(world: &World) -> String {
    fs::read_to_string(&world.linger)
        .expect("a setting")
        .trim()
        .to_owned()
}

/// Lets go of a program that waits on the named pipe, when the case ends.
struct Release(PathBuf);

impl Drop for Release {
    fn drop(&mut self) {
        use std::io::Write as _;

        // Read and write at once: opening a pipe that way does not wait for a partner.
        if let Ok(mut pipe) = fs::OpenOptions::new().read(true).write(true).open(&self.0) {
            let _ = pipe.write_all(b"\n");
        }
    }
}

#[test]
fn a_program_that_keeps_the_pipe_open_does_not_hold_the_command() {
    let world = World::new();
    let mut make = Command::new("/usr/bin/mkfifo");
    make.arg(world.gate());
    let made = world.bounded(make);
    assert!(made.success, "a named pipe is made: {}", made.said);
    let _release = Release(world.gate());
    // The stand-in starts a program that keeps the answer's pipe open until the case ends. A
    // command that waited for the pipe's end would not return within the case's own bound.
    let done = world.kr(&["host", "linger", "--json"], &[]);
    assert!(done.success, "the command returned: {}", done.said);
    assert!(
        done.said
            .replace([' ', '\n'], "")
            .contains("\"linger\":\"off\""),
        "the answer was read: {}",
        done.said
    );
}

#[test]
fn disable_leaves_lingering_that_was_turned_off_and_on_again_since() {
    let world = World::new();
    let on = world.kr(&["host", "linger", "--enable"], &[]);
    assert!(on.success, "{}", on.said);
    let status = world.kr(&["host", "linger", "--json"], &[]);
    let compact = |text: &str| text.replace([' ', '\n'], "");
    assert!(
        compact(&status.said).contains("\"recorded\":true"),
        "{}",
        status.said
    );
    // The person turns lingering off and on again for a need of their own: the login manager's
    // file is another one. The new file is made before the old one goes, so it is another file.
    let file = world.logind.join("kruser");
    let replacement = world.logind.join("kruser.new");
    fs::write(&replacement, "").expect("another file");
    fs::rename(&replacement, &file).expect("the file is replaced");
    let changed = world.kr(&["host", "linger", "--json"], &[]);
    assert!(
        compact(&changed.said).contains("\"recorded\":false"),
        "the status no longer says that this command turned it on: {}",
        changed.said
    );
    let off = world.kr(&["host", "linger", "--disable"], &[]);
    assert_eq!(
        setting(&world),
        "yes",
        "lingering that is not this command's stays on: {}",
        off.said
    );
    assert!(off.success, "{}", off.said);
    assert_eq!(world.called("loginctl disable-linger"), 0);
    assert!(!world.marker().exists(), "the record is taken away");
    assert!(
        off.said.contains("no longer this command's"),
        "{}",
        off.said
    );
}

#[test]
fn disable_changes_nothing_where_lingering_is_off_or_the_file_cannot_be_read() {
    // Lingering turned off by hand: the record goes, and nothing is changed.
    let world = World::new();
    assert!(world.kr(&["host", "linger", "--enable"], &[]).success);
    fs::write(&world.linger, "no\n").expect("the setting");
    let done = world.kr(&["host", "linger", "--disable"], &[]);
    assert!(done.success, "{}", done.said);
    assert_eq!(world.called("loginctl disable-linger"), 0);
    assert!(!world.marker().exists());
    // The login manager's file cannot be read: nothing is changed and the record stays.
    let world = World::new();
    assert!(world.kr(&["host", "linger", "--enable"], &[]).success);
    fs::remove_file(world.logind.join("kruser")).expect("the file goes");
    let done = world.kr(&["host", "linger", "--disable"], &[]);
    assert_eq!(setting(&world), "yes", "{}", done.said);
    assert_eq!(world.called("loginctl disable-linger"), 0);
    assert!(world.marker().exists(), "the record stays");
}

#[test]
fn a_record_that_cannot_be_removed_is_reported() {
    if uid() == 0 {
        kr_ipc::testing::stand_down("the superuser can remove what a mode forbids");
        return;
    }
    let world = World::new();
    assert!(world.kr(&["host", "linger", "--enable"], &[]).success);
    fs::write(&world.linger, "no\n").expect("the setting");
    let state = world.host.paths().state_root().to_path_buf();
    fs::set_permissions(&state, fs::Permissions::from_mode(0o500)).expect("a mode");
    let done = world.kr(&["host", "linger", "--disable"], &[]);
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).expect("a mode");
    assert!(
        !done.success && done.said.contains("could not be removed"),
        "a record that stays is reported: {}",
        done.said
    );
}

#[test]
fn an_unknown_setting_changes_nothing_and_is_not_an_administrators_refusal() {
    let world = World::new();
    fs::write(&world.linger, "maybe\n").expect("an answer that is neither yes nor no");
    let done = world.kr(&["host", "linger", "--enable"], &[]);
    assert_eq!(
        world.called("loginctl enable-linger"),
        0,
        "an unknown value changes nothing: {:?}",
        world.calls()
    );
    assert!(!done.success, "{}", done.said);
    assert!(
        done.said.contains("did not say whether it is on")
            && !done.said.contains("Ask an administrator"),
        "{}",
        done.said
    );
    assert!(!world.marker().exists());
}

#[test]
fn an_enable_that_was_carried_out_but_ended_with_a_failure_is_read_again_and_recorded() {
    let world = World::new();
    fs::write(&world.half, "").expect("the half-done enable");
    let done = world.kr(&["host", "linger", "--enable"], &[]);
    assert!(done.success, "{}", done.said);
    assert_eq!(setting(&world), "yes");
    assert!(
        world.marker().exists(),
        "lingering that is on and was made by this command has its record"
    );
}

#[test]
fn lingering_is_turned_off_again_where_its_record_cannot_be_made() {
    if uid() == 0 {
        kr_ipc::testing::stand_down("the superuser can write where a mode forbids");
        return;
    }
    let world = World::new();
    let state = world.host.paths().state_root().to_path_buf();
    fs::create_dir_all(&state).expect("the state folder");
    fs::set_permissions(&state, fs::Permissions::from_mode(0o500)).expect("a mode");
    let done = world.kr(&["host", "linger", "--enable"], &[]);
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).expect("a mode");
    assert_eq!(
        setting(&world),
        "no",
        "lingering is not left on with no record: {}",
        done.said
    );
    assert!(
        !done.success && done.said.contains("turned off again"),
        "{}",
        done.said
    );
    assert_eq!(world.called("loginctl disable-linger"), 1);
}

/// The stand-in for `loginctl` of the cases that name the end an enable reached: lingering is a
/// word in a file as before, and two files change what it does. While `@BLIND@` stands, the first
/// answer after an enable that was carried out is neither yes nor no; while `@STUCK@` stands, a
/// disable fails and changes nothing.
const LOGINCTL_ENDS: &str = r#"#!/bin/sh
echo "loginctl $*" >> "@CALLS@"
while [ "$#" -gt 0 ]; do
  case "$1" in
    --no-pager|--no-ask-password) shift ;;
    *) break ;;
  esac
done
case "$1" in
  show-user)
    case "$*" in *--property=Name*) echo kruser; exit 0 ;; esac
    if [ -f "@BLIND@" ] && [ -f "@FRESH@" ]; then rm -f "@FRESH@"; echo "?"; exit 0; fi
    read -r value < "@LINGER@"; echo "$value"; exit 0 ;;
  enable-linger)
    echo yes > "@LINGER@"; : > "@LOGIND@/kruser"; : > "@FRESH@"; exit 0 ;;
  disable-linger)
    if [ -f "@STUCK@" ]; then exit 1; fi
    echo no > "@LINGER@"; rm -f "@LOGIND@/kruser"; exit 0 ;;
  *) exit 1 ;;
esac
"#;

/// The two files that switch the stand-in of [`LOGINCTL_ENDS`].
struct Ends {
    blind: PathBuf,
    stuck: PathBuf,
}

/// Puts the stand-in of [`LOGINCTL_ENDS`] in the place of the world's `loginctl`.
fn with_ends(world: &World) -> Ends {
    let root = world.host.root();
    let ends = Ends {
        blind: root.join("linger-blind"),
        stuck: root.join("linger-stuck"),
    };
    let text = LOGINCTL_ENDS
        .replace("@CALLS@", &world.calls.display().to_string())
        .replace("@LINGER@", &world.linger.display().to_string())
        .replace("@LOGIND@", &world.logind.display().to_string())
        .replace("@BLIND@", &ends.blind.display().to_string())
        .replace("@STUCK@", &ends.stuck.display().to_string())
        .replace("@FRESH@", &root.join("linger-fresh").display().to_string());
    let file = world.tools.join("loginctl");
    fs::write(&file, text).expect("a stand-in");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).expect("a mode");
    ends
}

/// What `kr host linger --enable --json` printed: the document, and its field `end`.
fn end_of(done: &Done) -> (serde_json::Value, String) {
    let document: serde_json::Value = serde_json::from_str(&done.said)
        .unwrap_or_else(|error| panic!("the command printed a document: {error}: {}", done.said));
    let end = document["end"].as_str().unwrap_or_default().to_owned();
    (document, end)
}

#[test]
fn the_document_of_an_enable_names_the_end_it_reached_where_the_system_answers_plainly() {
    // Turned on and recorded.
    let world = World::new();
    let done = world.kr(&["host", "linger", "--enable", "--json"], &[]);
    let (document, end) = end_of(&done);
    assert!(done.success && document["ok"] == true, "{}", done.said);
    assert_eq!(end, "turned_on_and_recorded", "{}", done.said);
    assert!(world.marker().exists());

    // On already: left alone, and not recorded.
    let world = World::new();
    fs::write(&world.linger, "yes\n").expect("the setting");
    let done = world.kr(&["host", "linger", "--enable", "--json"], &[]);
    let (document, end) = end_of(&done);
    assert!(done.success && document["ok"] == true, "{}", done.said);
    assert_eq!(end, "already_on_and_left_alone", "{}", done.said);
    assert!(!world.marker().exists());

    // Refused by the system: a failure, with the end beside it.
    let world = World::new();
    fs::write(&world.refuse, "").expect("the refusal");
    let done = world.kr(&["host", "linger", "--enable", "--json"], &[]);
    let (document, end) = end_of(&done);
    assert!(!done.success && document["ok"] == false, "{}", done.said);
    assert_eq!(end, "refused_by_the_system", "{}", done.said);
    assert_eq!(document["linger"], "off", "{}", done.said);
}

#[test]
fn lingering_whose_value_cannot_be_read_back_is_turned_off_again_and_the_document_says_so() {
    let world = World::new();
    let ends = with_ends(&world);
    fs::write(&ends.blind, "").expect("the unreadable answer");
    let done = world.kr(&["host", "linger", "--enable", "--json"], &[]);
    let (document, end) = end_of(&done);
    assert_eq!(
        setting(&world),
        "no",
        "lingering is not left on where its value cannot be read back: {}",
        done.said
    );
    assert!(!done.success && document["ok"] == false, "{}", done.said);
    assert_eq!(end, "taken_back_value_unreadable", "{}", done.said);
    assert_eq!(world.called("loginctl disable-linger"), 1);
    assert!(!world.marker().exists(), "nothing is recorded");
    assert!(
        done.said.contains("turned off again"),
        "the words say so: {}",
        done.said
    );
}

#[test]
fn a_record_that_cannot_be_made_is_the_end_that_the_document_names() {
    if uid() == 0 {
        kr_ipc::testing::stand_down("the superuser can write where a mode forbids");
        return;
    }
    let world = World::new();
    let state = world.host.paths().state_root().to_path_buf();
    fs::create_dir_all(&state).expect("the state folder");
    fs::set_permissions(&state, fs::Permissions::from_mode(0o500)).expect("a mode");
    let done = world.kr(&["host", "linger", "--enable", "--json"], &[]);
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).expect("a mode");
    let (document, end) = end_of(&done);
    assert!(!done.success && document["ok"] == false, "{}", done.said);
    assert_eq!(end, "taken_back_record_not_written", "{}", done.said);
    assert_eq!(setting(&world), "no", "{}", done.said);
}

#[test]
fn a_taking_back_that_the_system_refuses_leaves_lingering_on_and_the_document_says_so() {
    if uid() == 0 {
        kr_ipc::testing::stand_down("the superuser can write where a mode forbids");
        return;
    }
    // The record cannot be made, and the system refuses to turn lingering off again.
    let world = World::new();
    let ends = with_ends(&world);
    fs::write(&ends.stuck, "").expect("the refusal to turn off");
    let state = world.host.paths().state_root().to_path_buf();
    fs::create_dir_all(&state).expect("the state folder");
    fs::set_permissions(&state, fs::Permissions::from_mode(0o500)).expect("a mode");
    let done = world.kr(&["host", "linger", "--enable", "--json"], &[]);
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).expect("a mode");
    let (document, end) = end_of(&done);
    assert!(!done.success && document["ok"] == false, "{}", done.said);
    assert_eq!(end, "taking_back_failed", "{}", done.said);
    assert_eq!(setting(&world), "yes", "{}", done.said);
    assert!(
        done.said
            .contains(&format!("loginctl disable-linger {}", uid())),
        "the plain command that turns it off is named: {}",
        done.said
    );

    // The value cannot be read back, and the system refuses to turn lingering off again.
    let world = World::new();
    let ends = with_ends(&world);
    fs::write(&ends.blind, "").expect("the unreadable answer");
    fs::write(&ends.stuck, "").expect("the refusal to turn off");
    let done = world.kr(&["host", "linger", "--enable", "--json"], &[]);
    let (document, end) = end_of(&done);
    assert!(!done.success && document["ok"] == false, "{}", done.said);
    assert_eq!(end, "taking_back_failed", "{}", done.said);
    assert_eq!(setting(&world), "yes", "{}", done.said);
}

#[test]
fn a_record_with_another_device_number_still_names_the_login_managers_file() {
    let world = World::new();
    assert!(world.kr(&["host", "linger", "--enable"], &[]).success);
    // The device's number can change at a reboot: the file number and the change time are the
    // same, and the device number is not.
    let text = fs::read_to_string(world.marker()).expect("the record");
    let other: String = text
        .lines()
        .map(|line| match line.strip_prefix("device ") {
            Some(number) => format!(
                "device {}\n",
                number.parse::<u64>().expect("a device number") + 1
            ),
            None => format!("{line}\n"),
        })
        .collect();
    assert_ne!(other, text, "the record's device number is changed");
    fs::write(world.marker(), &other).expect("the changed record");
    let status = world.kr(&["host", "linger", "--json"], &[]);
    assert!(
        status
            .said
            .replace([' ', '\n'], "")
            .contains("\"recorded\":true"),
        "{}",
        status.said
    );
    let off = world.kr(&["host", "linger", "--disable"], &[]);
    assert!(off.success, "{}", off.said);
    assert_eq!(
        setting(&world),
        "no",
        "lingering that this command turned on is turned off: {}",
        off.said
    );
    assert_eq!(world.called("loginctl disable-linger"), 1);
    assert!(!world.marker().exists(), "the record is taken away");
}

#[test]
fn taking_the_boot_start_back_says_that_lingering_stays_on_only_while_the_record_fits() {
    // The record fits: lingering is on and the login manager's file is the recorded one.
    let world = World::new();
    assert!(world.kr(&["host", "linger", "--enable"], &[]).success);
    let set = world.kr(&["host", "startup", "--set", "service"], &[]);
    assert!(set.success, "{}", set.said);
    let cleared = world.kr(&["host", "startup", "--clear"], &[]);
    assert!(cleared.success, "{}", cleared.said);
    assert!(
        cleared.said.contains("lingering stays on"),
        "a record that fits is said: {}",
        cleared.said
    );

    // The record is stale: lingering was turned off by hand, and the record still parses.
    let world = World::new();
    assert!(world.kr(&["host", "linger", "--enable"], &[]).success);
    fs::write(&world.linger, "no\n").expect("the setting");
    assert!(world.marker().exists(), "the record is there");
    let set = world.kr(&["host", "startup", "--set", "service"], &[]);
    assert!(set.success, "{}", set.said);
    let cleared = world.kr(&["host", "startup", "--clear"], &[]);
    assert!(cleared.success, "{}", cleared.said);
    assert!(
        !cleared.said.contains("lingering stays on"),
        "a record that does not fit is not said: {}",
        cleared.said
    );
}

/// A `kr` in `folder`: a link to this build's own, or a copy where the two are on different file
/// systems. The daemon a `kr` names stands beside it.
fn kr_in(folder: &std::path::Path) -> PathBuf {
    let own = std::path::Path::new(env!("CARGO_BIN_EXE_kr"));
    let placed = folder.join("kr");
    if fs::hard_link(own, &placed).is_err() {
        fs::copy(own, &placed).expect("a copy of kr");
    }
    placed
}

#[test]
fn a_program_in_a_folder_that_others_can_write_gets_no_unit_and_no_enable() {
    let world = World::new();
    let bin = world.host.root().join("bin");
    fs::create_dir_all(&bin).expect("a folder for a kr");
    let kr = kr_in(&bin);
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o777)).expect("a mode");
    // The plain service start: the check is the same for the unit that starts at boot, but this
    // host has not made its first start, so the boot choice would be refused for its keys first.
    let refused = world.kr_at(&kr, &["host", "startup", "--set", "service"], &[]);
    assert!(
        !refused.success && refused.said.contains("can be written by any account"),
        "a program that another account can replace is refused: {}",
        refused.said
    );
    assert!(
        refused.said.contains("bin"),
        "it names the folder: {}",
        refused.said
    );
    assert!(world.unit().is_none(), "no unit was written");
    assert_eq!(world.called("systemctl enable"), 0, "nothing was enabled");
    assert_eq!(
        world.called("systemctl daemon-reload"),
        0,
        "nothing was read"
    );
    // The same `kr` in a folder only this user can write is not refused for that.
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).expect("a mode");
    let plain = world.kr_at(&kr, &["host", "startup", "--set", "service"], &[]);
    assert!(plain.success, "the control: {}", plain.said);
    assert!(world.unit().is_some(), "the control wrote its unit");
}

#[test]
fn a_parent_step_after_a_folder_that_does_not_exist_yet_is_refused_for_the_unit_folder() {
    let world = World::new();
    let shared = world.home.join("shared");
    fs::create_dir(&shared).expect("a folder");
    // A group can write it, and the folders that the unit needs would be made inside it.
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o775)).expect("a mode");
    let through = format!("{}/missing/../shared", world.home.display());
    let refused = world.kr(
        &["host", "startup", "--set", "service"],
        &[("XDG_CONFIG_HOME", &through)],
    );
    assert!(
        !refused.success
            && refused
                .said
                .contains("holds `..` after a folder that does not exist yet"),
        "a `..` after a folder that is not there yet is refused: {}",
        refused.said
    );
    assert!(
        refused.said.contains("missing"),
        "it names the path: {}",
        refused.said
    );
    assert!(
        !shared.join("systemd").exists() && !world.home.join("missing").exists(),
        "nothing was made, in the shared folder or beside it"
    );
    assert!(world.unit().is_none(), "no unit was written");
    assert_eq!(world.called("systemctl enable"), 0, "nothing was enabled");
    // The control: a `..` after a folder that is there is followed, and the same start goes
    // through.
    let config = world.home.join(".config");
    fs::create_dir(&config).expect("a folder");
    fs::set_permissions(&config, fs::Permissions::from_mode(0o700)).expect("a mode");
    let through = format!("{}/.config/../.config", world.home.display());
    let plain = world.kr(
        &["host", "startup", "--set", "service"],
        &[("XDG_CONFIG_HOME", &through)],
    );
    assert!(plain.success, "the control: {}", plain.said);
    assert!(world.unit().is_some(), "the control wrote its unit");
}

#[test]
fn the_check_up_to_the_real_root_names_a_folder_of_the_case_that_others_can_write() {
    let host = TempHost::create();
    let open = host.root().join("open");
    fs::create_dir(&open).expect("a folder");
    fs::set_permissions(&open, fs::Permissions::from_mode(0o777)).expect("a mode");
    let program = open.join("daemon");
    fs::write(&program, "").expect("a program");
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).expect("a mode");
    let why = kr_client::writers::check(&program, std::path::Path::new("/"), uid(), None)
        .expect_err("a folder that any account can write is refused");
    let said = format!("{why}");
    assert!(said.contains("can be written by any account"), "{said}");
    assert!(said.contains("open"), "it names that folder: {said}");
}

#[test]
fn a_clean_chain_in_the_cases_tree_passes_and_a_link_to_an_open_folder_does_not() {
    let host = TempHost::create();
    let top = host.root();
    let safe = top.join("safe");
    fs::create_dir(&safe).expect("a folder");
    fs::set_permissions(&safe, fs::Permissions::from_mode(0o755)).expect("a mode");
    let program = safe.join("daemon");
    fs::write(&program, "").expect("a program");
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).expect("a mode");
    assert!(kr_client::writers::check(&program, top, uid(), None).is_ok());
    // A link in the chain is followed, and its target is held to the same rule.
    let open = top.join("open");
    fs::create_dir(&open).expect("a folder");
    fs::set_permissions(&open, fs::Permissions::from_mode(0o775)).expect("a mode");
    fs::write(open.join("daemon"), "").expect("a program");
    symlink(&open, top.join("via")).expect("a link");
    let why = kr_client::writers::check(&top.join("via/daemon"), top, uid(), None)
        .expect_err("a link to a folder that a group can write is refused");
    let said = format!("{why}");
    assert!(said.contains("can be written by a group"), "{said}");
    assert!(said.contains("open"), "{said}");
    // The words give the cure as a command that names the folder.
    let folder = fs::canonicalize(&open).expect("the folder");
    assert!(
        said.contains(&format!("chmod g-w {}", folder.display())),
        "the words give chmod g-w for the folder: {said}"
    );
    // A chain that holds a folder of another account is refused.
    if uid() != 0 {
        let other = kr_client::writers::check(&program, top, uid() + 1, None)
            .expect_err("a program of another account is refused");
        assert!(format!("{other}").contains("belongs to another account"));
    }
}

#[test]
fn a_units_program_is_checked_up_to_the_real_root_when_no_test_input_is_set() {
    // This process sets no `KR_TESTING_WRITERS_TOP`, so the unit's check runs with the stop the
    // product gives it. Its answer for the program is the answer of the plain check up to the
    // root; the folder of the unit is clean and stops at the case's own tree.
    assert!(std::env::var_os("KR_TESTING_WRITERS_TOP").is_none());
    let host = TempHost::create();
    let top = host.root();
    let program = top.join("daemon");
    fs::write(&program, "").expect("a program");
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).expect("a mode");
    let units = top.join("units");
    fs::create_dir(&units).expect("a folder");
    fs::set_permissions(&units, fs::Permissions::from_mode(0o755)).expect("a mode");
    let to_the_root = kr_client::writers::check(
        &program,
        std::path::Path::new(kr_client::writers::ROOT),
        uid(),
        None,
    );
    let by_the_unit =
        kr_cli::writers::refuse_unit(&program, &units.join("kr.service"), Some(top), uid());
    // Where no folder that others can write stands above the case's tree, both answers are Ok and
    // the case holds nothing: it stands down, with a notice, and does not pass.
    if to_the_root.is_ok() {
        kr_ipc::testing::stand_down("no open folder stands above the case's temporary folder");
        return;
    }
    assert!(
        by_the_unit.is_err(),
        "the unit's check of its program does not run to the root: {by_the_unit:?} against {to_the_root:?}"
    );
}
