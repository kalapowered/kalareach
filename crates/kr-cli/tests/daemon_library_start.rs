//! A command that starts the control daemon says why it did not start, within seconds and not at
//! the bound of its wait, when the daemon's security library cannot start.
//!
//! The test build of the daemon fails its start when `KR_TEST_CRYPTO_DOWN` names the file it runs
//! from, so a case fails the daemon and no other program: the `kr` that starts it is healthy. The
//! daemon is the real one, behind the script that gives it its keys in files, and the `kr` is the
//! real one on a host of the case's own. The standalone start and the service start are each run
//! through the real wait; a stand-in daemon that writes the library line of its own process and stays
//! alive shows that the standalone wait does not stop before its child has ended.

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

/// The variable that names the program image whose start fails.
const DOWN: &str = "KR_TEST_CRYPTO_DOWN";

/// How a command says that the daemon it started did not start, up to the daemon's log.
const WORDS_BEGIN: &str = "the control daemon did not start: This copy of KalaReach cannot start its security library, so it did not run and changed nothing; what it writes is in ";

/// And what follows the log: the ask, for a command.
const WORDS_END: &str = ". You can run the command again; if this message comes back, get help at reach.kala.to/support.";

/// How long a command is given to say it, where it is told as soon as the daemon has ended. A wait
/// that runs its bound takes 30 seconds.
const SECONDS: Duration = Duration::from_secs(15);

/// A release whose control daemon keeps its keys in the environment's own files and not in the
/// person's credential store. The script is the program a start runs, and hands over to the daemon
/// with `exec`, so the process a start makes is the daemon itself, and its image is
/// `kr-controller-real`.
fn with_keys_in_files(release: Assembled) -> Assembled {
    release
        .with_program(
            "kr-controller-real",
            &Assembled::program_bytes("kr-controller"),
        )
        .with_program(
            "kr-controller",
            "#!/bin/sh\ncase \"$1\" in --version) echo kr-controller; exit 0;; esac\n\
             real=\"$(dirname \"$0\")/kr-controller-real\"\n\
             case \" $* \" in *\" --secret-store \"*) exec \"$real\" \"$@\";; esac\n\
             exec \"$real\" --secret-store file \"$@\"\n"
                .as_bytes(),
        )
}

/// The daemon's own image in `host`'s store, which the variable names.
fn daemon_image(host: &Host, release: &Assembled) -> PathBuf {
    let real = host
        .store
        .release_directory(release.name())
        .join("bin")
        .join("kr-controller-real");
    std::fs::canonicalize(real).expect("the daemon's own file")
}

/// The command that creates a session, and so starts a daemon where none runs.
fn new_session_arguments(host: &Host) -> Vec<String> {
    [
        "--json",
        "new",
        "--shell-mode",
        "native_compat",
        "--invisible",
        "--headless",
        "--cwd",
        &host.tree.root().display().to_string(),
        "--shell",
        &default_shell(),
        "--startup",
        "interactive",
    ]
    .map(str::to_owned)
    .to_vec()
}

/// Selects the standalone start as `kr host startup --set standalone` records it.
fn select_standalone(host: &Host) {
    kr_ipc::paths::write_owner_only_file(
        &host.tree.environment().state_dir().join("config.json"),
        br#"{"version": 1, "revision": 1, "startup": {"controller": "standalone"}}"#,
    )
    .expect("writes the configuration document");
}

/// KR-REQ-07.12: a standalone start whose daemon cannot start its library says so as soon as the
/// daemon has ended, in the words of a command, and ends as a daemon that did not answer does.
#[test]
fn a_standalone_start_whose_daemon_cannot_start_its_library_says_so_in_seconds() {
    let host = Host::bare();
    let one = with_keys_in_files(Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1));
    host.install(&one);
    select_standalone(&host);
    let daemon = daemon_image(&host, &one);

    let began = Instant::now();
    let (output, said) = host.kr_json_with(
        &[(DOWN, daemon.as_os_str())],
        &new_session_arguments(&host)
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
    );
    // The command ends as one whose daemon did not answer does, with status 1 and the
    // environment's own code, never with the status or the code of a command whose own library
    // cannot start.
    assert_eq!(output.status.code(), Some(1), "{said}");
    assert_eq!(said["ok"], false, "{said}");
    assert_eq!(said["code"], "ENVIRONMENT_UNAVAILABLE", "{said}");
    assert_eq!(said["exit_code"], 1, "{said}");
    // It says what a command says of a daemon that did not start, with the daemon's log, and says it
    // as soon as the daemon has ended, not at the bound of its wait.
    let message = said["message"].as_str().unwrap_or_default();
    assert!(message.starts_with(WORDS_BEGIN), "{message}");
    assert!(message.ends_with(WORDS_END), "{message}");
    assert!(
        message.contains("controller.log"),
        "it names the daemon's log: {message}"
    );
    assert!(
        !message.contains("seconds"),
        "it did not wait out a bound: {message}"
    );
    assert!(
        began.elapsed() < SECONDS,
        "it said so after {:?}, which is the bound's order and not the daemon's end",
        began.elapsed()
    );
}

/// Takes the variable that fails a daemon's start out of the case's own manager again.
#[cfg(target_os = "linux")]
struct TakenOut<'a>(&'a user_manager::UserManager);

#[cfg(target_os = "linux")]
impl Drop for TakenOut<'_> {
    fn drop(&mut self) {
        let _ = user_manager::bounded(
            self.0.systemctl(&["unset-environment", DOWN]),
            user_manager::TEARDOWN_BOUND,
        );
    }
}

/// KR-REQ-07.12: the same through the user's service manager: the manager's daemon wrote its three
/// lines and ended, and the command says so as soon as it has read them.
///
/// The case needs a user service manager of its own, which a host may not have. It then says why on
/// standard error in one line that begins `stood down` and names the case; a run that sets
/// `KR_REQUIRE_SERVICE_MANAGER` fails it instead.
#[cfg(target_os = "linux")]
#[test]
fn a_service_start_whose_daemon_cannot_start_its_library_says_so_in_seconds() {
    let host = Host::bare();
    let home = host.scratch("home");
    let manager = match user_manager::UserManager::start(&home, host.tree.holder()) {
        Ok(manager) => manager,
        Err(why) => {
            user_manager::not_tested_here(&why);
            return;
        }
    };
    let one = with_keys_in_files(Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1));
    host.install(&one);
    let daemon = daemon_image(&host, &one);
    // The variable names this case's own daemon image and no other, so no other daemon of the
    // manager fails its start; it is taken out of the manager again when the case ends, and when
    // it panics.
    let _taken_out_again = TakenOut(&manager);
    // The units the manager starts take their environment from the manager, not from `kr`.
    let set = user_manager::bounded(
        manager.systemctl(&["set-environment", &format!("{DOWN}={}", daemon.display())]),
        user_manager::TEARDOWN_BOUND,
    )
    .expect("the manager answers");
    assert!(
        set.status.success(),
        "{}",
        String::from_utf8_lossy(&set.stderr)
    );
    let manager_of_kr = [
        ("HOME", home.as_os_str()),
        ("XDG_RUNTIME_DIR", manager.runtime.as_os_str()),
    ];
    let (chosen, said) = host.kr_json_with(
        &manager_of_kr,
        &["host", "startup", "--set", "service", "--json"],
    );
    assert!(
        chosen.status.success(),
        "kr host startup: {said} {}",
        String::from_utf8_lossy(&chosen.stderr)
    );

    let began = Instant::now();
    let (output, said) = host.kr_json_with(
        &manager_of_kr,
        &new_session_arguments(&host)
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
    );
    // The time is the command's, taken before the manager is read for the message.
    let took = began.elapsed();
    eprintln!(
        "the command said: {}",
        said["message"].as_str().unwrap_or_default()
    );
    let held = what_the_manager_holds(&manager, &host);
    assert_eq!(
        output.status.code(),
        Some(1),
        "{said}\nthe manager held: {held}"
    );
    assert_eq!(said["ok"], false, "{said}\nthe manager held: {held}");
    assert_eq!(
        said["code"], "ENVIRONMENT_UNAVAILABLE",
        "{said}\nthe manager held: {held}"
    );
    assert_eq!(said["exit_code"], 1, "{said}\nthe manager held: {held}");
    // It says what a command says of a daemon that did not start, with the daemon's log, and says it
    // as soon as the manager's daemon has ended, not at the bound of its wait. The expected message
    // is the words of a library that did not start; a wait that ran its bound says "did not answer
    // within 30 seconds" instead, with the process it holds or the doubt that it holds none.
    let message = said["message"].as_str().unwrap_or_default();
    assert!(
        message.starts_with(WORDS_BEGIN),
        "{message}\nthe manager held: {held}"
    );
    assert!(
        message.ends_with(WORDS_END),
        "{message}\nthe manager held: {held}"
    );
    assert!(
        message.contains("controller.log"),
        "it names the daemon's log: {message}\nthe manager held: {held}"
    );
    assert!(
        !message.contains("seconds"),
        "it did not wait out a bound: {message}\nthe manager held: {held}"
    );
    assert!(
        took < SECONDS,
        "it said so after {took:?}, which is the bound's order and not the daemon's end\nthe \
         manager held: {held}"
    );
}

/// What the case's own manager holds of the daemon's unit once a start has ended, for a case that
/// fails: the process it runs, the last execution's process and start time, and how that ended.
#[cfg(target_os = "linux")]
fn what_the_manager_holds(manager: &user_manager::UserManager, host: &Host) -> String {
    let unit = format!("kr-controller-{}.service", host.tree.environment_id());
    let shown = user_manager::bounded(
        manager.systemctl(&[
            "show",
            "--property=MainPID",
            "--property=ExecMainPID",
            "--property=ExecMainCode",
            "--property=ExecMainStatus",
            "--property=ExecMainStartTimestampMonotonic",
            &unit,
        ]),
        user_manager::TEARDOWN_BOUND,
    );
    match shown {
        Ok(shown) => String::from_utf8_lossy(&shown.stdout).replace('\n', " "),
        Err(why) => format!("not read: {why}"),
    }
}

/// What the `systemctl` of a case does besides running the real one.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy)]
enum Wrapped {
    /// Nothing but the hold of the read after the start request, below.
    HoldsTheRead,
    /// The hold, and one start time of the unit's last execution printed for every `show`, so that
    /// the one read after the request shows no execution that began after the one before it.
    HoldsTheReadAndTheStartTime,
    /// The hold, and the `start` command run for real and then answered with a failure.
    FailsTheStartAfterRunningIt,
    /// The hold, and the `start` command answered with a failure and not run.
    FailsTheStartWithoutRunningIt,
    /// The hold, and the first read of the unit's start time, which comes before the start
    /// request, answered with a failure; the `start` command is run for real and then answered
    /// with a failure.
    FailsTheReadBeforeTheStart,
    /// The hold, and the read of the unit's start time that follows the start request answered
    /// with a failure; the `start` command is run for real and then answered with a failure.
    FailsTheReadAfterTheStart,
    /// The hold, and the wrapper removes itself after the read of the unit's start time that
    /// precedes the start request. The command's `PATH` holds only the wrapper's folder, so the
    /// `start` command cannot be run.
    RemovesItselfBeforeTheStart,
}

/// How long the `systemctl` of a case holds the read that follows a start request, by the clock.
/// The product bounds that read at ten seconds, and the hold, with the one nested command that can
/// run past it, is clearly shorter.
#[cfg(target_os = "linux")]
const HOLD_SECONDS: u32 = 5;

/// The bound of each `systemctl` command that the wrapper itself runs, in seconds.
#[cfg(target_os = "linux")]
const NESTED_SECONDS: u32 = 2;

/// A directory with a `systemctl` that runs the real one and changes only what `how` says. In every
/// form the first `show` that follows a `start` is held, for at most `HOLD_SECONDS` by the clock,
/// until the real manager reports no main process for the unit: the daemon has ended when the
/// command reads which process it started, whatever the load of the machine. A form that means "the
/// start succeeded" hands on the real `start` command's status, except where that command failed
/// and the manager's own properties show that the unit was executed: a manager can fail the start
/// job of a daemon that ran and ended at once, and the form then answers 0, so that the case sees
/// the successful start it stands for. The real command's status is written to `start-status`. The
/// script is written aside as text and placed by a process of its own, as the recording tools are.
#[cfg(target_os = "linux")]
fn a_systemctl_wrapped(root: &Path, how: Wrapped) -> PathBuf {
    let directory = root.join("wrapped-systemctl");
    std::fs::create_dir(&directory).expect("a folder for the wrapped systemctl");
    let quoted = |name: &str| kr_worker::testing::shell_quoted(&directory.join(name));
    let print = match how {
        Wrapped::HoldsTheReadAndTheStartTime => {
            "awk '/^ExecMainStartTimestampMonotonic=/ { print \"ExecMainStartTimestampMonotonic=5000000\"; next } { print }' \"$out\"\n"
        }
        _ => "cat \"$out\"\n",
    };
    let fails = format!(
        "if [ \"$starting\" = yes ]; then : > {}; echo 'start failed' >&2; ",
        quoted("start-failed")
    );
    let before_the_run = match how {
        Wrapped::FailsTheStartWithoutRunningIt => format!("{fails}exit 1; fi\n"),
        _ => String::new(),
    };
    let after_the_run = match how {
        Wrapped::FailsTheStartAfterRunningIt
        | Wrapped::FailsTheReadBeforeTheStart
        | Wrapped::FailsTheReadAfterTheStart => format!("{fails}status=1; fi\n"),
        Wrapped::FailsTheStartWithoutRunningIt | Wrapped::RemovesItselfBeforeTheStart => {
            String::new()
        }
        Wrapped::HoldsTheRead | Wrapped::HoldsTheReadAndTheStartTime => format!(
            "if [ \"$starting\" = yes ] && [ \"$status\" != 0 ]; then\n\
             \x20 began=$(timeout {NESTED_SECONDS} systemctl --user show \
             --property=ExecMainStartTimestampMonotonic --value \"$last\")\n\
             \x20 if [ -n \"$began\" ] && [ \"$began\" != 0 ]; then status=0; fi\n\
             fi\n"
        ),
    };
    let asked_file = quoted("start-asked");
    let reads_the_start_time = "timed=no\n\
         for argument in \"$@\"; do\n\
         \x20 [ \"$argument\" = --property=ExecMainStartTimestampMonotonic ] && timed=yes\n\
         done\n";
    let fails_the_read = match how {
        Wrapped::FailsTheReadBeforeTheStart => format!(
            "if [ \"$timed\" = yes ] && [ ! -e {asked_file} ]; then : > {}; echo 'read failed' >&2; \
             exit 1; fi\n",
            quoted("read-failed")
        ),
        Wrapped::FailsTheReadAfterTheStart => format!(
            "if [ \"$timed\" = yes ] && [ -e {asked_file} ]; then : > {}; echo 'read failed' >&2; \
             exit 1; fi\n",
            quoted("read-failed")
        ),
        _ => String::new(),
    };
    let removes_itself = match how {
        Wrapped::RemovesItselfBeforeTheStart => format!(
            "if [ \"$timed\" = yes ] && [ ! -e {asked_file} ]; then : > {}; rm -f -- {}; fi\n",
            quoted("removed"),
            quoted("systemctl")
        ),
        _ => String::new(),
    };
    if matches!(how, Wrapped::RemovesItselfBeforeTheStart) {
        std::fs::write(directory.join("path-only"), "")
            .expect("marks the folder as the only one on the PATH");
    }
    let text = directory.join("systemctl.text");
    std::fs::write(
        &text,
        format!(
            "#!/bin/sh\n\
             PATH=/usr/bin:/bin\n\
             out={out}\n\
             starting=no\n\
             for argument in \"$@\"; do\n\
             \x20 [ \"$argument\" = start ] && : > {asked} && starting=yes\n\
             done\n\
             shows=no\n\
             for argument in \"$@\"; do\n\
             \x20 [ \"$argument\" = show ] && shows=yes\n\
             done\n\
             for last; do :; done\n\
             if [ \"$shows\" = yes ] && [ -e {asked} ] && [ ! -e {held} ]; then\n\
             \x20 : > {held}\n\
             \x20 until=$(( $(date +%s) + {HOLD_SECONDS} ))\n\
             \x20 expired=yes\n\
             \x20 while [ \"$(date +%s)\" -lt \"$until\" ]; do\n\
             \x20   [ \"$(timeout {NESTED_SECONDS} systemctl --user show --property=MainPID --value \"$last\")\" = 0 ] && {{ expired=no; break; }}\n\
             \x20   sleep 0.1\n\
             \x20 done\n\
             \x20 [ \"$expired\" = no ] || : > {hold_expired}\n\
             fi\n\
             {reads_the_start_time}\
             {fails_the_read}\
             {before_the_run}\
             systemctl \"$@\" > \"$out\"\n\
             status=$?\n\
             {removes_itself}\
             if [ \"$starting\" = yes ]; then echo \"$status\" > {start_status}; fi\n\
             {after_the_run}\
             {print}\
             exit $status\n",
            out = quoted("shown"),
            asked = quoted("start-asked"),
            held = quoted("read-held"),
            start_status = quoted("start-status"),
            hold_expired = quoted("hold-expired"),
        ),
    )
    .expect("writes the holding systemctl");
    kr_ipc::testing::place_program(&text, &directory.join("systemctl"));
    directory
}

/// The daemon that the manager is asked to start.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy)]
enum Daemon {
    /// The real daemon, whose security library cannot start: it writes its library line and ends.
    CannotStartItsLibrary,
    /// A program that ends with status 1 at once and writes no line.
    EndsAtOnce,
}

/// What a command that starts the daemon through the case's own manager said and took, and what the
/// manager held afterwards.
#[cfg(target_os = "linux")]
struct Through {
    output: Output,
    said: Value,
    took: Duration,
    /// The environment's id.
    id: String,
    /// The process of the unit's last execution as the manager holds it, `ExecMainPID`, which is
    /// the process the manager started for the command where the start ran a daemon. It is none
    /// where the manager holds no execution of the unit: it answers `0` for a unit that it never
    /// ran, and `0` is no process. An answer that is no number fails the command's helper.
    process: Option<u32>,
    /// The folder of the case's `systemctl` wrapper, which holds the markers of what it injected
    /// and the status of the real start command.
    wrapper: PathBuf,
    /// The daemon's log.
    log: PathBuf,
    /// The host, kept so that its tree stands until the case ends: the wrapper's folder with its
    /// markers and the daemon's log are read after the command has run, and go with the tree.
    _host: Host,
}

/// The command that restarts the control daemon, and so starts one where none runs.
#[cfg(target_os = "linux")]
fn restart_arguments(_host: &Host) -> Vec<String> {
    ["--json", "host", "restart"].map(str::to_owned).to_vec()
}

/// Starts the daemon through a user service manager of the case's own with the command that
/// `arguments` gives, with `systemctl` as the wrapper in the directory `wrapper` makes (it is given
/// the case's folder) put first on the command's `PATH`, and returns what the command said, with how
/// long it took. The real start command's status and the manager's version are printed, so that a
/// case that fails shows them. A host with no user service manager says so, as the cases above do,
/// and gets none.
#[cfg(target_os = "linux")]
fn a_service_start_through(
    daemon: Daemon,
    arguments: fn(&Host) -> Vec<String>,
    wrapper: impl FnOnce(&Path) -> PathBuf,
) -> Option<Through> {
    let host = Host::bare();
    let home = host.scratch("home");
    let manager = match user_manager::UserManager::start(&home, host.tree.holder()) {
        Ok(manager) => manager,
        Err(why) => {
            user_manager::not_tested_here(&why);
            return None;
        }
    };
    let one = Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1);
    let one = match daemon {
        Daemon::CannotStartItsLibrary => with_keys_in_files(one),
        Daemon::EndsAtOnce => one.with_program(
            "kr-controller",
            "#!/bin/sh\ncase \"$1\" in --version) echo kr-controller; exit 0;; esac\nexit 1\n"
                .as_bytes(),
        ),
    };
    host.install(&one);
    let _taken_out_again = TakenOut(&manager);
    if matches!(daemon, Daemon::CannotStartItsLibrary) {
        let daemon = daemon_image(&host, &one);
        let set = user_manager::bounded(
            manager.systemctl(&["set-environment", &format!("{DOWN}={}", daemon.display())]),
            user_manager::TEARDOWN_BOUND,
        )
        .expect("the manager answers");
        assert!(
            set.status.success(),
            "{}",
            String::from_utf8_lossy(&set.stderr)
        );
    }
    let manager_of_kr = [
        ("HOME", home.as_os_str()),
        ("XDG_RUNTIME_DIR", manager.runtime.as_os_str()),
    ];
    let (chosen, said) = host.kr_json_with(
        &manager_of_kr,
        &["host", "startup", "--set", "service", "--json"],
    );
    assert!(
        chosen.status.success(),
        "kr host startup: {said} {}",
        String::from_utf8_lossy(&chosen.stderr)
    );

    let directory = wrapper(host.tree.root());
    // A wrapper that removes itself leaves nothing else to find the command by.
    let tail = if directory.join("path-only").exists() {
        ""
    } else {
        ":/usr/bin:/bin"
    };
    let path = format!("{}{tail}", directory.display());
    let began = Instant::now();
    let (output, said) = host.kr_json_with(
        &[
            manager_of_kr[0],
            manager_of_kr[1],
            ("PATH", std::ffi::OsStr::new(&path)),
        ],
        &arguments(&host)
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
    );
    let took = began.elapsed();
    eprintln!(
        "the command said: {}",
        said["message"].as_str().unwrap_or_default()
    );
    let unit = format!("kr-controller-{}.service", host.tree.environment_id());
    let read = |line: &[&str]| {
        user_manager::bounded(manager.systemctl(line), user_manager::TEARDOWN_BOUND)
            .map(|read| String::from_utf8_lossy(&read.stdout).trim().to_owned())
            .unwrap_or_else(|why| format!("not read: {why}"))
    };
    // `0` is the manager's answer for a unit that it never ran: no process. An answer that is no
    // number is not taken for that, so that a case that expects no process tests its set-up.
    let answer = read(&["show", "--property=ExecMainPID", "--value", &unit]);
    let process = match answer.parse::<u32>() {
        Ok(0) => None,
        Ok(number) => Some(number),
        Err(why) => panic!("the manager's ExecMainPID for {unit} is no number ({why}): {answer}"),
    };
    let version = read(&["--version"]);
    let status = std::fs::read_to_string(directory.join("start-status")).unwrap_or_default();
    eprintln!(
        "the real start command ended with status {}; {}",
        status.trim(),
        version.lines().next().unwrap_or_default()
    );
    Some(Through {
        output,
        said,
        took,
        id: host.tree.environment_id().to_string(),
        process,
        wrapper: directory,
        log: host.tree.environment().state_dir().join("controller.log"),
        _host: host,
    })
}

/// KR-REQ-07.12: a service wait that is given the process the manager started names it even when
/// the daemon has ended before the command reads the manager. The `systemctl` of the case holds the
/// read that follows the start request until the manager reports no main process, which is the
/// state the hosted runner's manager is found in, and the command then takes the process from the
/// last execution the manager keeps, since that began after the one it held before the request. The
/// daemon's own line, written by that process, ends the wait within seconds with the words of a
/// library that did not start.
///
/// It needs a user service manager of its own, as the cases above do.
#[cfg(target_os = "linux")]
#[test]
fn a_service_wait_takes_the_process_of_a_daemon_that_ended_before_the_manager_was_read() {
    let Some(Through {
        output, said, took, ..
    }) = a_service_start_through(
        Daemon::CannotStartItsLibrary,
        new_session_arguments,
        |root| a_systemctl_wrapped(root, Wrapped::HoldsTheRead),
    )
    else {
        return;
    };
    assert_eq!(output.status.code(), Some(1), "{said}");
    assert_eq!(said["code"], "ENVIRONMENT_UNAVAILABLE", "{said}");
    // The expected message is the words of a library that did not start, with the daemon's log.
    let message = said["message"].as_str().unwrap_or_default();
    assert!(message.starts_with(WORDS_BEGIN), "{message}");
    assert!(message.ends_with(WORDS_END), "{message}");
    assert!(
        took < SECONDS,
        "it said so after {took:?}, which is the bound's order and not the daemon's end: {message}"
    );
}

/// KR-REQ-07.12: a start time of the last execution that did not grow past the one held before the
/// request is not a start of this request. The `systemctl` of the case prints the same start time
/// for every `show`, with the daemon already ended, so the manager names no process that this
/// request started: the wait takes no process, does not stop at the daemon's own line, and ends at
/// its bound with the log's record said with the doubt that it may not be from this start.
///
/// It needs a user service manager of its own, as the cases above do.
#[cfg(target_os = "linux")]
#[test]
fn a_service_wait_takes_no_retained_process_whose_start_time_did_not_grow() {
    let Some(Through {
        output, said, took, ..
    }) = a_service_start_through(
        Daemon::CannotStartItsLibrary,
        new_session_arguments,
        |root| a_systemctl_wrapped(root, Wrapped::HoldsTheReadAndTheStartTime),
    )
    else {
        return;
    };
    assert_eq!(output.status.code(), Some(1), "{said}");
    assert_eq!(said["code"], "ENVIRONMENT_UNAVAILABLE", "{said}");
    // The expected message is the deadline's, with the doubt form and no process number.
    let message = said["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("did not answer within 30 seconds"),
        "it waited out its bound: {message}"
    );
    assert!(
        took >= Duration::from_secs(30),
        "and the wait ran its 30 seconds, not less, before it said so: after {took:?}"
    );
    assert!(
        message.contains(
            "the log ends with a record that a security library did not start; it may not be \
             from this start"
        ),
        "and said what the log ends with, with the doubt: {message}"
    );
    assert!(
        !message.contains("(process "),
        "and named no process, since the manager named none: {message}"
    );
}

/// The failure of the start command that a failed `start` of the case's manager is, for environment
/// `id`: the command, and how it ended.
#[cfg(target_os = "linux")]
fn the_failed_start_of(id: &str) -> String {
    format!(
        "the service manager's start command for environment {id} failed: systemctl --user start \
         kr-controller-{id}.service ended with exit status: 1"
    )
}

/// The whole sentence of a start command that failed, with the one clause of what the manager's
/// record showed after it.
#[cfg(target_os = "linux")]
fn the_failed_start_said(id: &str, clause: &str) -> String {
    format!("{}; {clause}", the_failed_start_of(id))
}

/// The clause of a new process that the manager recorded for the daemon's unit.
#[cfg(target_os = "linux")]
fn a_new_process_clause(process: u32) -> String {
    format!("the manager recorded a new process for the daemon's unit (process {process})")
}

/// The clause that the library line of the process adds, with the daemon's log.
#[cfg(target_os = "linux")]
fn the_library_clause(process: u32, log: &Path) -> String {
    format!(
        "process {process} wrote into the daemon's log, {}, that its security library did not start",
        kr_client::shown::spelled(log)
    )
}

/// The clause of the manager's record that shows no new process for the unit.
#[cfg(target_os = "linux")]
const NO_NEW_PROCESS_CLAUSE: &str =
    "the manager's record shows no new process for the daemon's unit";

/// The clause of a record that does not show whether the manager started the daemon.
#[cfg(target_os = "linux")]
const NOT_SHOWN_CLAUSE: &str =
    "what the manager holds does not show whether it started the daemon for this request";

/// What a person can do, as the command says it after a library that did not start.
#[cfg(target_os = "linux")]
fn the_ask() -> &'static str {
    WORDS_END.trim_start_matches(". ")
}

/// The sentence that `kr host restart` frames, from the frame's words to the full stop that ends the
/// sentence: the first full stop followed by a space, or the one that ends the message.
#[cfg(target_os = "linux")]
fn framed_by_the_restart(message: &str) -> &str {
    let from = message
        .find("This command's start failed: ")
        .unwrap_or_else(|| panic!("the restart did not frame a failed start: {message}"));
    let rest = &message[from..];
    &rest[..rest.find(". ").map_or(rest.len(), |at| at + 1)]
}

/// What a `kr host restart --json` that failed after the manager's start command ran said: the
/// failure's status and code, the whole `launched` value (the manager's start and no process), the
/// whole sentence that the restart frames, and the pending sentence. A sentence that goes with an
/// ask has it follow once, as a sentence of its own. The wrapper's hold did not expire, and its
/// marker of the event that it injected stands.
#[cfg(target_os = "linux")]
macro_rules! assert_a_restart_that_asked {
    ($through:expr, $sentence:expr, $ask:expr, $marker:expr) => {{
    let through: &Through = &$through;
    let sentence: &str = $sentence;
    let ask: Option<&str> = $ask;
    let marker: &str = $marker;
    let Through {
        output,
        said,
        wrapper,
        ..
    } = through;
    assert_eq!(output.status.code(), Some(1), "{said}");
    assert_eq!(said["code"], "ENVIRONMENT_UNAVAILABLE", "{said}");
    assert_eq!(said["exit_code"], 1, "{said}");
    assert_eq!(
        said["launched"],
        serde_json::json!({"start": "systemd", "pid": null}),
        "{said}"
    );
    let message = said["message"].as_str().unwrap_or_default();
    assert_eq!(
        framed_by_the_restart(message),
        format!("This command's start failed: {sentence}."),
        "{message}"
    );
    assert!(
        message.contains("The requested daemon may still start."),
        "{message}"
    );
    match ask {
        Some(ask) => {
            assert!(
                message.contains(&format!("{sentence}. {ask}")),
                "the ask follows the sentence: {message}"
            );
            assert_eq!(message.matches(ask).count(), 1, "{message}");
            assert!(
                !message.contains(&format!("{ask}.")),
                "a doubled full stop: {message}"
            );
        }
        None => assert!(
            !message.contains("get help at"),
            "no ask was due: {message}"
        ),
    }
    assert!(
        !message.contains("did not start the control daemon")
            && !message.contains("started the control daemon"),
        "{message}"
    );
    assert!(
        wrapper.join(marker).exists(),
        "the wrapper did not inject the event it stands for ({marker}): {message}"
    );
    assert!(
        !wrapper.join("hold-expired").exists(),
        "the wrapper's hold expired: {message}"
    );
    }};
}

/// KR-REQ-07.12: a start command that the manager answers with a failure, after it ran the daemon
/// and the daemon ended, says that the manager recorded a new process for the daemon's unit and what
/// that process wrote into the daemon's log, and then what a person can do. The `systemctl` of the
/// case runs the real `start` and then ends with a failure, as a manager can fail the start job of a
/// daemon that ran and ended at once; the manager holds the daemon it started, whose library line
/// stands in the log, and the command says so after one look at the log, within seconds.
///
/// It needs a user service manager of its own, as the cases above do.
#[cfg(target_os = "linux")]
#[test]
fn a_failed_start_command_after_a_daemon_that_could_not_start_its_library_says_so() {
    let Some(Through {
        output,
        said,
        took,
        id,
        process,
        log,
        _host,
        ..
    }) = a_service_start_through(
        Daemon::CannotStartItsLibrary,
        new_session_arguments,
        |root| a_systemctl_wrapped(root, Wrapped::FailsTheStartAfterRunningIt),
    )
    else {
        return;
    };
    assert_eq!(output.status.code(), Some(1), "{said}");
    assert_eq!(said["code"], "ENVIRONMENT_UNAVAILABLE", "{said}");
    // The expected message is the failure with the clause of the new process and of its library
    // line, then the ask as a sentence of its own.
    let message = said["message"].as_str().unwrap_or_default();
    let process = process.expect("the manager holds the daemon it ran");
    let sentence = the_failed_start_said(
        &id,
        &format!(
            "{}; {}",
            a_new_process_clause(process),
            the_library_clause(process, &log)
        ),
    );
    assert_eq!(message, format!("{sentence}{WORDS_END}"));
    assert!(
        took < SECONDS,
        "it said so after {took:?}, which is the bound's order and not the daemon's end: {message}"
    );
}

/// KR-REQ-07.12: a start command that the manager answers with a failure, with no daemon started,
/// says that the manager's record shows no new process for the daemon's unit. The `systemctl` of the
/// case answers the `start` with a failure and does not run it, so the manager holds no execution of
/// the unit (its start time stays 0, before and after) and no library line stands in the log.
///
/// It needs a user service manager of its own, as the cases above do.
#[cfg(target_os = "linux")]
#[test]
fn a_failed_start_command_with_no_daemon_started_says_the_record_shows_no_new_process() {
    let Some(Through {
        output,
        said,
        took,
        id,
        process,
        ..
    }) = a_service_start_through(
        Daemon::CannotStartItsLibrary,
        new_session_arguments,
        |root| a_systemctl_wrapped(root, Wrapped::FailsTheStartWithoutRunningIt),
    )
    else {
        return;
    };
    assert_eq!(output.status.code(), Some(1), "{said}");
    assert_eq!(said["code"], "ENVIRONMENT_UNAVAILABLE", "{said}");
    let message = said["message"].as_str().unwrap_or_default();
    assert_eq!(process, None, "the manager ran nothing for the unit");
    assert_eq!(message, the_failed_start_said(&id, NO_NEW_PROCESS_CLAUSE));
    assert!(
        took < SECONDS,
        "it said so after {took:?}, with no wait: {message}"
    );
}

/// KR-REQ-07.12: a start command that the manager answers with a failure after it ran a daemon that
/// ended at once, with no line in the log, says that the manager recorded a new process for the
/// daemon's unit and names the process the manager holds. The `systemctl` of the case runs the real
/// `start` and then ends with a failure; the daemon is a program that ends with status 1 and writes
/// nothing, so no library line can add to the clause.
///
/// It needs a user service manager of its own, as the cases above do.
#[cfg(target_os = "linux")]
#[test]
fn a_failed_start_command_after_a_daemon_that_ended_at_once_says_the_manager_recorded_it() {
    let Some(Through {
        output,
        said,
        took,
        id,
        process,
        ..
    }) = a_service_start_through(Daemon::EndsAtOnce, new_session_arguments, |root| {
        a_systemctl_wrapped(root, Wrapped::FailsTheStartAfterRunningIt)
    })
    else {
        return;
    };
    assert_eq!(output.status.code(), Some(1), "{said}");
    assert_eq!(said["code"], "ENVIRONMENT_UNAVAILABLE", "{said}");
    let message = said["message"].as_str().unwrap_or_default();
    let process = process.expect("the manager holds the daemon it ran");
    assert_eq!(
        message,
        the_failed_start_said(&id, &a_new_process_clause(process))
    );
    assert!(
        took < SECONDS,
        "it said so after {took:?}, with no wait: {message}"
    );
}

/// KR-REQ-07.12: `kr host restart` whose start command cannot be run, because the `systemctl` is
/// gone from the only folder on the command's `PATH` after the read that precedes the start, asked
/// the manager nothing: `launched` is null, the sentence is the one for a manager that did not start
/// the daemon, and the message does not say that the requested daemon may still start.
///
/// It needs a user service manager of its own, as the cases above do.
#[cfg(target_os = "linux")]
#[test]
fn a_restart_whose_start_command_could_not_be_run_asked_nothing_and_leaves_nothing_pending() {
    let Some(Through {
        output,
        said,
        id,
        process,
        wrapper,
        _host,
        ..
    }) = a_service_start_through(Daemon::EndsAtOnce, restart_arguments, |root| {
        a_systemctl_wrapped(root, Wrapped::RemovesItselfBeforeTheStart)
    })
    else {
        return;
    };
    assert_eq!(output.status.code(), Some(1), "{said}");
    assert_eq!(said["code"], "ENVIRONMENT_UNAVAILABLE", "{said}");
    assert_eq!(said["exit_code"], 1, "{said}");
    assert!(said["launched"].is_null(), "{said}");
    let message = said["message"].as_str().unwrap_or_default();
    assert_eq!(
        framed_by_the_restart(message),
        format!(
            "This command's start failed: the service manager did not start the control daemon \
             for environment {id}: systemctl --user start kr-controller-{id}.service could not be \
             run: entity not found (os error 2)."
        ),
        "{message}"
    );
    assert!(
        !message.contains("The requested daemon may still start."),
        "{message}"
    );
    assert!(
        wrapper.join("removed").exists(),
        "the wrapper did not remove itself: {message}"
    );
    assert_eq!(process, None, "the manager ran nothing for the unit");
    assert!(
        !wrapper.join("hold-expired").exists(),
        "the wrapper's hold expired: {message}"
    );
}

/// KR-REQ-07.12: `kr host restart` through a manager whose start command failed after it ran a
/// daemon that wrote its library line says that the manager recorded a new process, what that
/// process wrote and where the log is; `launched` names the manager with no process, the pending
/// sentence is there, and what a person can do follows the framed sentence once.
///
/// It needs a user service manager of its own, as the cases above do.
#[cfg(target_os = "linux")]
#[test]
fn a_restart_whose_failed_start_command_recorded_a_process_that_wrote_its_line_says_what_it_wrote()
{
    let Some(through) =
        a_service_start_through(Daemon::CannotStartItsLibrary, restart_arguments, |root| {
            a_systemctl_wrapped(root, Wrapped::FailsTheStartAfterRunningIt)
        })
    else {
        return;
    };
    let process = through
        .process
        .expect("the manager holds the daemon it ran");
    let sentence = the_failed_start_said(
        &through.id,
        &format!(
            "{}; {}",
            a_new_process_clause(process),
            the_library_clause(process, &through.log)
        ),
    );
    assert_a_restart_that_asked!(through, &sentence, Some(the_ask()), "start-failed");
}

/// KR-REQ-07.12: the same where the daemon ended at once and wrote no line: the sentence says that
/// the manager recorded a new process, with its number, and nothing follows it but the pending
/// sentence.
///
/// It needs a user service manager of its own, as the cases above do.
#[cfg(target_os = "linux")]
#[test]
fn a_restart_whose_failed_start_command_recorded_a_process_that_wrote_nothing_says_so() {
    let Some(through) = a_service_start_through(Daemon::EndsAtOnce, restart_arguments, |root| {
        a_systemctl_wrapped(root, Wrapped::FailsTheStartAfterRunningIt)
    }) else {
        return;
    };
    let process = through
        .process
        .expect("the manager holds the daemon it ran");
    let sentence = the_failed_start_said(&through.id, &a_new_process_clause(process));
    assert_a_restart_that_asked!(through, &sentence, None, "start-failed");
}

/// KR-REQ-07.12: `kr host restart` through a manager whose start command failed without running
/// the daemon says that the manager's record shows no new process for the unit. The manager holds no
/// execution of the unit, which this case reads from the manager itself, and the request is still
/// recorded as made through the manager and pending.
///
/// It needs a user service manager of its own, as the cases above do.
#[cfg(target_os = "linux")]
#[test]
fn a_restart_whose_failed_start_command_ran_nothing_says_the_record_shows_no_new_process() {
    let Some(through) = a_service_start_through(Daemon::EndsAtOnce, restart_arguments, |root| {
        a_systemctl_wrapped(root, Wrapped::FailsTheStartWithoutRunningIt)
    }) else {
        return;
    };
    assert_eq!(
        through.process, None,
        "the manager ran nothing for the unit"
    );
    let sentence = the_failed_start_said(&through.id, NO_NEW_PROCESS_CLAUSE);
    assert_a_restart_that_asked!(through, &sentence, None, "start-failed");
}

/// KR-REQ-07.12: `kr host restart` whose read of the manager before the start command failed, and
/// whose start command then ran the daemon and failed, says that what the manager holds does not
/// show whether it started the daemon. The manager's own state shows that it did: this case reads
/// the process that the unit ran.
///
/// It needs a user service manager of its own, as the cases above do.
#[cfg(target_os = "linux")]
#[test]
fn a_restart_whose_read_before_the_failed_start_command_failed_says_nothing_is_shown() {
    let Some(through) = a_service_start_through(Daemon::EndsAtOnce, restart_arguments, |root| {
        a_systemctl_wrapped(root, Wrapped::FailsTheReadBeforeTheStart)
    }) else {
        return;
    };
    assert!(
        through.process.is_some(),
        "the manager ran the daemon, which the sentence does not claim"
    );
    assert!(
        through.wrapper.join("start-failed").exists(),
        "the start command did not fail"
    );
    let sentence = the_failed_start_said(&through.id, NOT_SHOWN_CLAUSE);
    assert_a_restart_that_asked!(through, &sentence, None, "read-failed");
}

/// KR-REQ-07.12: the same where the read after the failed start command failed.
///
/// It needs a user service manager of its own, as the cases above do.
#[cfg(target_os = "linux")]
#[test]
fn a_restart_whose_read_after_the_failed_start_command_failed_says_nothing_is_shown() {
    let Some(through) = a_service_start_through(Daemon::EndsAtOnce, restart_arguments, |root| {
        a_systemctl_wrapped(root, Wrapped::FailsTheReadAfterTheStart)
    }) else {
        return;
    };
    assert!(
        through.process.is_some(),
        "the manager ran the daemon, which the sentence does not claim"
    );
    assert!(
        through.wrapper.join("start-failed").exists(),
        "the start command did not fail"
    );
    let sentence = the_failed_start_said(&through.id, NOT_SHOWN_CLAUSE);
    assert_a_restart_that_asked!(through, &sentence, None, "read-failed");
}

/// KR-REQ-07.12: a service wait does not stop at the library line of a process other than the one
/// the manager named. The manager's daemon is a stand-in that writes that line with the number 1,
/// which no daemon of a user manager has, and stays alive: the wait runs its bound and says what the
/// log ends with, with the doubt that the record may not be from this start.
///
/// It needs a user service manager of its own, as the case above does.
#[cfg(target_os = "linux")]
#[test]
fn a_service_wait_does_not_stop_at_the_library_line_of_another_process() {
    let host = Host::bare();
    let home = host.scratch("home");
    let manager = match user_manager::UserManager::start(&home, host.tree.holder()) {
        Ok(manager) => manager,
        Err(why) => {
            user_manager::not_tested_here(&why);
            return;
        }
    };
    let script = format!(
        "#!/bin/sh\ncase \"$1\" in --version) echo kr-controller; exit 0;; esac\n\
         printf 'kr-controller: its security library did not start (process 1)\\n' >&2\n\
         n=0\nwhile [ -d '{}' ] && [ \"$n\" -lt 1200 ]; do sleep 0.1; n=$((n + 1)); done\n",
        host.tree.root().display()
    );
    let release = Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1)
        .with_program("kr-controller", script.as_bytes());
    host.install(&release);
    let manager_of_kr = [
        ("HOME", home.as_os_str()),
        ("XDG_RUNTIME_DIR", manager.runtime.as_os_str()),
    ];
    let (chosen, said) = host.kr_json_with(
        &manager_of_kr,
        &["host", "startup", "--set", "service", "--json"],
    );
    assert!(
        chosen.status.success(),
        "kr host startup: {said} {}",
        String::from_utf8_lossy(&chosen.stderr)
    );

    let began = Instant::now();
    let (output, said) = host.kr_json_with(
        &manager_of_kr,
        &new_session_arguments(&host)
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
    );
    eprintln!(
        "the command said: {}",
        said["message"].as_str().unwrap_or_default()
    );
    assert_eq!(output.status.code(), Some(1), "{said}");
    assert_eq!(said["code"], "ENVIRONMENT_UNAVAILABLE", "{said}");
    // The expected message is the deadline's, with the process the manager named, "(process ", and
    // the doubt clause, since the line's number is not that process's. A wait that took the line
    // for the daemon's says the words of a library that did not start instead.
    let message = said["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("did not answer within 30 seconds"),
        "it waited out its bound: {message}"
    );
    assert!(
        began.elapsed() >= Duration::from_secs(30),
        "and the wait ran its 30 seconds, not less, before it said so: after {:?}",
        began.elapsed()
    );
    assert!(
        message.contains(
            "the log ends with a record that a security library did not start; it may not be \
             from this start"
        ),
        "and said what the log ends with, with the doubt: {message}"
    );
    assert!(
        !message.contains("did not start:"),
        "and did not take the line for the daemon's end: {message}"
    );
}

/// KR-REQ-07.12: a standalone wait does not stop at the library line while the process it started
/// is still running. The stand-in daemon writes that line with its own process number and stays
/// alive, so only a wait that skipped the check that the child ended would stop on it; this one
/// waits out its bound and says what it found, which is a daemon that is still running, and that
/// the log ends with a record of a library that did not start, without a doubt whose it is: the
/// number is this start's own. It ends as a daemon that did not answer does, and not as one whose
/// library did not start.
#[test]
fn a_standalone_wait_does_not_stop_at_a_library_line_while_its_daemon_is_still_running() {
    let host = Host::bare();
    select_standalone(&host);
    let installation = host.tree.root().join("stand-in-installation");
    std::fs::create_dir(&installation).expect("a folder for the installation");
    for name in ["kr", "kr-attach-guard"] {
        kr_ipc::testing::place_program(
            &support::command_binaries().join(name),
            &installation.join(name),
        );
    }
    let script = host.tree.root().join("stand-in-daemon.sh");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nprintf 'kr-controller: its security library did not start (process %s)\\n' \
             \"$$\"\nn=0\nwhile [ -d '{}' ] && [ \"$n\" -lt 1200 ]; do sleep 0.1; n=$((n + 1)); done\n",
            host.tree.root().display()
        ),
    )
    .expect("writes the stand-in daemon");
    kr_ipc::testing::place_program(&script, &installation.join("kr-controller"));

    let began = Instant::now();
    let output = {
        let mut command = host.command(&installation.join("kr"), &[]);
        command.args(new_session_arguments(&host));
        let child = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("kr runs");
        finish_within(child, Duration::from_secs(300))
    };
    let said: Value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
    assert_eq!(output.status.code(), Some(1), "{said}");
    assert_eq!(said["code"], "ENVIRONMENT_UNAVAILABLE", "{said}");
    let message = said["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("did not answer within 30 seconds"),
        "it waited out its bound: {message}"
    );
    assert!(
        began.elapsed() >= Duration::from_secs(30),
        "and the wait ran its 30 seconds, not less, before it said so: after {:?}",
        began.elapsed()
    );
    assert!(
        message.contains("it is still running"),
        "and found the daemon still running: {message}"
    );
    assert!(
        !message.contains("did not start:"),
        "and did not take the line for the daemon's end: {message}"
    );
    assert_eq!(said["exit_code"], 1, "{said}");
    assert!(
        message.contains("the log ends with a record that a security library did not start"),
        "and said what the log ends with: {message}"
    );
    assert!(
        !message.contains("may not be from this start"),
        "which is this start's own daemon's record, so it carries no doubt: {message}"
    );
}

/// KR-REQ-07.12: a start whose daemon answers late is waited for while another process's library
/// line is the last line the log holds. The program the start runs ends at once, as one does that
/// finds another daemon serving the environment, having written that line with the number of
/// another process; the daemon that serves is that process, and it answers a few seconds later. The
/// start does not take the line for its own child's, so the late answer is the end of the start.
#[test]
fn a_daemon_that_answers_late_is_waited_for_while_another_process_library_line_stands() {
    let host = Host::bare();
    let one = Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1)
        .with_program(
            "kr-controller-real",
            &Assembled::program_bytes("kr-controller"),
        )
        .with_program(
            "kr-controller",
            "#!/bin/sh\ncase \"$1\" in --version) echo kr-controller; exit 0;; esac\n\
             real=\"$(dirname \"$0\")/kr-controller-real\"\n\
             ( sleep 4; exec \"$real\" --secret-store file \"$@\" ) </dev/null >/dev/null 2>&1 &\n\
             printf 'kr-controller: its security library did not start (process %s)\\n' \"$!\" >&2\n\
             exit 0\n"
                .as_bytes(),
        );
    host.install(&one);
    select_standalone(&host);

    let began = Instant::now();
    let (output, said) = host.kr_json_with(
        &[],
        &new_session_arguments(&host)
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
    );
    assert!(
        output.status.success(),
        "the start waited for the daemon that answered: {said} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !said.to_string().contains("security library"),
        "and said nothing of a library that did not start: {said}"
    );
    assert!(
        began.elapsed() >= Duration::from_secs(3),
        "the daemon that answered is the one that came up late, after {:?}",
        began.elapsed()
    );
}
