//! `kr host update --policy`: choosing whether this host may switch itself to the releases an
//! update channel publishes.
//!
//! The host is assembled as the update suite assembles it: a store with one release current, whose
//! own `kr` runs. Turning the policy to automatic is a ceremony at a terminal outside every session
//! that ends with a typed word, so those cases run `kr` in a terminal window of their own; turning
//! it to manual is a restriction and runs with no terminal at all.
//!
//! A Windows host runs no automatic update in this release: the command is refused there, and the
//! two Windows cases state that refusal. The cases that run an automatic update, or read a release
//! the channel publishes, run where the host does: the channel's fixtures name `.tar.gz` files, and
//! a Windows host takes `.zip` files from a channel.

// The host and the releases come from the update suite's harness, which this file uses a part of.
#![allow(dead_code, unused_imports)]

mod stored_formats;
mod support;
#[path = "../../kr-controller/tests/teardown/mod.rs"]
mod teardown;

include!("support/update_harness.rs");
include!("support/update_channel.rs");

/// A loopback address, which `http` may name; the channel here is never read.
const SOURCE: &str = "http://127.0.0.1:8790/host";

/// A host whose current release is one `kr` runs as.
fn installed() -> Host {
    let host = Host::bare();
    host.install(&first());
    host
}

/// Runs this host's `kr` with no terminal and nothing typed.
fn kr(host: &Host, arguments: &[&str]) -> Output {
    host.run(&host.store.stable(Program::Kr), arguments)
}

/// The configuration document's contents, or none while nothing has written it.
fn document(host: &Host) -> Option<Value> {
    std::fs::read(host.tree.environment().state_dir().join("config.json"))
        .ok()
        .map(|bytes| serde_json::from_slice(&bytes).expect("the document is JSON"))
}

/// Asserts that the host chose nothing: its document, if there is one, has no updates section, so
/// it updates when a person runs the command.
fn assert_nothing_chosen(host: &Host) {
    assert!(
        document(host).is_none_or(|document| document.get("updates").is_none()),
        "no updates section was written: {:?}",
        document(host)
    );
}

/// What the command printed on its error stream.
fn said(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// KR-REQ-26.09: choosing automatic is a ceremony at a terminal. A command with no terminal is
/// refused, with nothing written, before it asks anything.
#[cfg(not(windows))]
#[test]
fn automatic_is_refused_with_no_terminal_and_writes_nothing() {
    let host = installed();
    let output = kr(
        &host,
        &[
            "host",
            "update",
            "--policy",
            "automatic",
            "--source",
            SOURCE,
        ],
    );
    assert!(!output.status.success(), "{}", said(&output));
    assert!(
        said(&output).contains("this command needs a terminal"),
        "{}",
        said(&output)
    );
    assert_nothing_chosen(&host);
}

/// KR-REQ-26.09: the choice is refused before the person is asked for anything when it cannot be
/// written: a source that is not a channel address, or no source at all, or a source with the other
/// policy. Each refusal names what is wrong, and nothing is written.
#[test]
fn a_choice_that_cannot_be_written_is_refused_before_a_terminal_is_wanted() {
    let host = installed();
    // A Windows host refuses the choice before it reads the source, so the sources are tried on the
    // hosts that read them.
    #[cfg(not(windows))]
    for source in [
        "ftp://updates.builder.example/host",
        "http://updates.builder.example/host",
        "https://user@updates.builder.example/host",
        "https://updates.builder.example/host?channel=1",
    ] {
        let output = kr(
            &host,
            &[
                "host",
                "update",
                "--policy",
                "automatic",
                "--source",
                source,
            ],
        );
        assert!(!output.status.success(), "{source}");
        assert!(
            said(&output).contains("updates.source"),
            "{source}: {}",
            said(&output)
        );
    }
    let without = kr(&host, &["host", "update", "--policy", "automatic"]);
    assert!(!without.status.success());
    assert!(
        said(&without).contains("--source"),
        "automatic names a source: {}",
        said(&without)
    );
    let with_manual = kr(
        &host,
        &["host", "update", "--policy", "manual", "--source", SOURCE],
    );
    assert!(!with_manual.status.success());
    assert!(
        said(&with_manual).contains("--source"),
        "manual takes no source: {}",
        said(&with_manual)
    );
    assert_nothing_chosen(&host);
}

/// KR-REQ-26.09: the policy is a mode of its own: it does not go with an archive or a check, the
/// source goes with it alone, and a policy that is neither of the two is refused by the parser,
/// each in the words of its own kind of refusal. The same command with none of that is taken.
#[test]
fn the_policy_does_not_go_with_an_archive_or_a_check() {
    let host = installed();
    for (arguments, refused) in [
        (
            &[
                "host",
                "update",
                "--policy",
                "manual",
                "--archive",
                "release.tar.gz",
            ][..],
            "cannot be used together",
        ),
        (
            &["host", "update", "--policy", "manual", "--check"][..],
            "cannot be used together",
        ),
        (
            &["host", "update", "--policy", "sometimes"][..],
            "a value this argument does not take",
        ),
        (
            &["host", "update", "--source", SOURCE][..],
            "a required argument was not given",
        ),
    ] {
        let output = kr(&host, arguments);
        assert_eq!(
            output.status.code(),
            Some(2),
            "{arguments:?}: {}",
            said(&output)
        );
        assert!(
            said(&output).contains(refused),
            "{arguments:?}: {}",
            said(&output)
        );
    }
    let taken = kr(&host, &["host", "update", "--policy", "manual"]);
    assert!(taken.status.success(), "{}", said(&taken));
    assert_nothing_chosen(&host);
}

/* -------------------------------------------------------------------------------------------- */
/* A terminal window                                                                             */
/* -------------------------------------------------------------------------------------------- */

/// A terminal window `kr` runs in, with the person's side of it: what the window has shown, and a
/// way to type.
#[cfg(unix)]
struct Window {
    _terminal: portable_pty::PtyPair,
    shell: Box<dyn portable_pty::Child + Send + Sync>,
    typing: Box<dyn std::io::Write + Send>,
    seen: Arc<Mutex<Vec<u8>>>,
}

#[cfg(unix)]
impl Drop for Window {
    fn drop(&mut self) {
        let _ = self.shell.kill();
        let _ = self.shell.wait();
    }
}

#[cfg(unix)]
impl Window {
    /// Opens a window whose shell runs this host's `kr` with `arguments` and the host's own
    /// environment, `more` added, prints the status it ended with, and then reads one line of its
    /// own, so the window stays open until the test is done with it.
    fn run(host: &Host, arguments: &[&str], more: &[(&str, &str)]) -> Self {
        let kr = host.store.stable(Program::Kr);
        let started = host.command(&kr, arguments);
        let terminal = portable_pty::native_pty_system()
            .openpty(portable_pty::PtySize {
                rows: 24,
                cols: 200,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("opens a terminal");
        let mut command = portable_pty::CommandBuilder::new("/bin/sh");
        command.arg("-c");
        // The shell ignores the interrupt a Ctrl-C raises, so that it outlives the command it runs
        // and the test can read what the command left; `kr` installs its own handler.
        command.arg(
            "trap '' INT; \"$KR\" \"$@\"; echo \"kr ended $?\"; IFS= read -r first; echo \"first:$first\"",
        );
        command.arg("sh");
        for argument in arguments {
            command.arg(argument);
        }
        command.env_clear();
        for (name, value) in started.get_envs() {
            if let Some(value) = value {
                command.env(name, value);
            }
        }
        for (name, value) in more {
            command.env(name, value);
        }
        command.env("KR", kr.display().to_string());
        command.cwd(started.get_current_dir().expect("a working folder"));
        let typing = terminal.master.take_writer().expect("a writer");
        let shell = terminal
            .slave
            .spawn_command(command)
            .expect("starts the window's shell");
        let mut reader = terminal.master.try_clone_reader().expect("a reader");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let collected = Arc::clone(&seen);
        std::thread::spawn(move || {
            use std::io::Read as _;

            let mut buffer = [0_u8; 4096];
            while let Ok(read) = reader.read(&mut buffer) {
                if read == 0 {
                    break;
                }
                collected
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .extend_from_slice(&buffer[..read]);
            }
        });
        Self {
            _terminal: terminal,
            shell,
            typing,
            seen,
        }
    }

    /// What the window has shown so far, with the terminal's own line endings made plain.
    fn shown(&self) -> String {
        String::from_utf8_lossy(
            &self
                .seen
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
        .replace("\r\n", "\n")
    }

    /// Waits until the window has shown `marker`, and returns what it has shown. It fails when it
    /// never does.
    fn wait_for(&self, marker: &str) -> String {
        let started = Instant::now();
        loop {
            let shown = self.shown();
            if shown.contains(marker) {
                return shown;
            }
            assert!(
                started.elapsed() < LIVENESS_DEADLINE,
                "the window never showed {marker:?}: {}",
                shown.escape_debug()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Types one line, as a person does.
    fn type_line(&mut self, line: &str) {
        self.typing
            .write_all(format!("{line}\n").as_bytes())
            .and_then(|()| self.typing.flush())
            .expect("types into the window");
    }

    /// Waits for `kr` to end, and returns the status it ended with and everything the window
    /// showed.
    fn ended(&self) -> (i32, String) {
        let shown = self.wait_for("kr ended ");
        let status = shown
            .split("kr ended ")
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|word| word.parse().ok())
            .unwrap_or_else(|| panic!("the window shows a status: {}", shown.escape_debug()));
        (status, shown)
    }
}

/// KR-REQ-26.09: choosing automatic inside a session is refused: a session's agent could type the
/// word, so the choice is made at a terminal outside every one. Nothing is written.
#[cfg(unix)]
#[test]
fn automatic_is_refused_inside_a_session_and_writes_nothing() {
    let host = installed();
    let window = Window::run(
        &host,
        &[
            "host",
            "update",
            "--policy",
            "automatic",
            "--source",
            SOURCE,
        ],
        &[("KR_SESSION", "1")],
    );
    let (status, shown) = window.ended();
    assert_ne!(status, 0, "{}", shown.escape_debug());
    assert!(
        shown.contains("inside a KalaReach session"),
        "{}",
        shown.escape_debug()
    );
    assert!(
        !shown.contains("Type automatic"),
        "nothing was asked: {}",
        shown.escape_debug()
    );
    assert_nothing_chosen(&host);
}

/// KR-REQ-26.09: a store a package manager filled is updated by it. Choosing automatic there is
/// refused, naming the package manager, before the person is asked for the word.
#[cfg(unix)]
#[test]
fn automatic_is_refused_where_a_package_manager_installed_the_releases() {
    let host = installed();
    std::fs::write(host.store.root().join("installer"), "apt\n").expect("names an installer");
    let window = Window::run(
        &host,
        &[
            "host",
            "update",
            "--policy",
            "automatic",
            "--source",
            SOURCE,
        ],
        &[],
    );
    let (status, shown) = window.ended();
    assert_ne!(status, 0, "{}", shown.escape_debug());
    assert!(
        shown.contains("package manager"),
        "{}",
        shown.escape_debug()
    );
    assert!(
        !shown.contains("Type automatic"),
        "nothing was asked: {}",
        shown.escape_debug()
    );
    assert_nothing_chosen(&host);
}

/// KR-REQ-26.09: the person reads what automatic does and types the word. A word that is not it
/// writes nothing; the word writes the policy and the source, and the choice is reported with the
/// document as its source. No flag skips the question.
#[cfg(unix)]
#[test]
fn automatic_is_chosen_only_by_the_typed_word() {
    let host = installed();
    let arguments = [
        "host",
        "update",
        "--policy",
        "automatic",
        "--source",
        SOURCE,
    ];

    let mut wrong = Window::run(&host, &arguments, &[]);
    wrong.wait_for("Type automatic to turn automatic updates on: ");
    wrong.type_line("yes");
    let (status, shown) = wrong.ended();
    assert_ne!(status, 0, "{}", shown.escape_debug());
    assert!(
        shown.contains("nothing was changed"),
        "{}",
        shown.escape_debug()
    );
    assert_nothing_chosen(&host);

    let mut right = Window::run(&host, &arguments, &[]);
    let asked = right.wait_for("Type automatic to turn automatic updates on: ");
    assert!(
        asked.contains(SOURCE),
        "the person reads the channel they confirm: {}",
        asked.escape_debug()
    );
    assert!(
        asked.contains("installs no timer"),
        "and that this installs no timer: {}",
        asked.escape_debug()
    );
    right.type_line("automatic");
    let (status, shown) = right.ended();
    assert_eq!(status, 0, "{}", shown.escape_debug());
    let written = document(&host).expect("the document was written");
    assert_eq!(written["updates"]["policy"], "automatic", "{written}");
    assert_eq!(written["updates"]["source"], SOURCE, "{written}");
    assert_eq!(written["level"], 10, "{written}");

    // No flag stands for the word: a command that names none is still asked.
    let mut again = Window::run(&host, &arguments, &[]);
    again.wait_for("Type automatic to turn automatic updates on: ");
    again.type_line("no");
    assert_ne!(again.ended().0, 0);
}

/// KR-REQ-26.09: turning the policy to manual is a restriction: it asks for no terminal and no
/// word, takes the whole section out of the document, and so lets the document's level fall to what
/// its other sections need. Doing it again changes nothing.
#[cfg(unix)]
#[test]
fn manual_takes_the_section_out_with_no_terminal_and_no_word() {
    let host = installed();
    let mut window = Window::run(
        &host,
        &[
            "host",
            "update",
            "--policy",
            "automatic",
            "--source",
            SOURCE,
        ],
        &[],
    );
    window.wait_for("Type automatic to turn automatic updates on: ");
    window.type_line("automatic");
    assert_eq!(window.ended().0, 0);
    assert_eq!(document(&host).expect("written")["level"], 10);

    let output = kr(&host, &["host", "update", "--policy", "manual"]);
    assert!(output.status.success(), "{}", said(&output));
    assert_nothing_chosen(&host);
    let written = document(&host).expect("the document is still there");
    assert!(written.get("updates").is_none(), "{written}");
    assert!(
        written["level"].as_u64().is_some_and(|level| level < 10),
        "the level fell with the section: {written}"
    );
    let revision = written["revision"].clone();

    let again = kr(&host, &["host", "update", "--policy", "manual"]);
    assert!(again.status.success(), "{}", said(&again));
    assert_eq!(
        document(&host).expect("still there")["revision"],
        revision,
        "a host that is manual already is not written again"
    );
}

/// KR-REQ-26.09: automatic updates are not offered on Windows, where nothing of this release runs
/// one: the command says so in plain words, and writes nothing.
#[cfg(windows)]
#[test]
fn automatic_is_refused_on_windows_and_writes_nothing() {
    let host = installed();
    let output = kr(
        &host,
        &[
            "host",
            "update",
            "--policy",
            "automatic",
            "--source",
            SOURCE,
        ],
    );
    assert!(!output.status.success(), "{}", said(&output));
    assert!(
        said(&output).contains("not available on Windows"),
        "{}",
        said(&output)
    );
    assert_nothing_chosen(&host);
}

/* -------------------------------------------------------------------------------------------- */
/* The automatic update's guards                                                                 */
/* -------------------------------------------------------------------------------------------- */

/// The release `installed` makes current.
fn first() -> Assembled {
    Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1)
}

/// `release` packed as an archive in the host's own scratch folder.
fn packed(host: &Host, release: &Assembled) -> PathBuf {
    let archive = host.scratch("archives").join(format!(
        "{}.tar.gz",
        release.name().as_str().replace('+', "-")
    ));
    release.archive(&archive);
    archive
}

/// `kr host update --archive` as a person runs it.
fn explicit(host: &Host, archive: &Path) -> (Output, Value) {
    host.kr_json(&[
        "host",
        "update",
        "--archive",
        &archive.display().to_string(),
        "--json",
    ])
}

/// `kr host update --automatic --archive`, as an automatic cycle runs the update.
fn automatic(host: &Host, archive: &Path) -> (Output, Value) {
    automatic_with(host, &host.store.stable(Program::Kr), archive)
}

/// As [`automatic`], by the `kr` at `kr`, on a host whose document chooses automatic updates: the
/// automatic update reads the policy before it does anything.
fn automatic_with(host: &Host, kr: &Path, archive: &Path) -> (Output, Value) {
    choose_channel(host, SOURCE);
    automatic_run(host, kr, archive)
}

/// `kr host update --automatic --archive` as the document finds it.
fn automatic_run(host: &Host, kr: &Path, archive: &Path) -> (Output, Value) {
    let output = host.run(
        kr,
        &[
            "host",
            "update",
            "--automatic",
            "--archive",
            &archive.display().to_string(),
            "--json",
        ],
    );
    let said = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
    (output, said)
}

/// Everything a failed command said, on either stream.
fn words(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// Asserts that an update that was refused left the host as it was: the first release current, and
/// the refused one nowhere in the store.
fn assert_not_admitted(host: &Host, refused: &Assembled) {
    assert_eq!(
        host.store.current().expect("reads"),
        Some(first().name().clone()),
        "the current release is as it was"
    );
    assert!(
        !host.store.release_directory(refused.name()).exists(),
        "the refused release was not admitted into the store"
    );
}

/// KR-REQ-26.09: a release that carries the root that follows the host's is taken by the update a
/// person runs, and not by an automatic one: a root changes hands only where a person decided it.
#[cfg(not(windows))]
#[test]
fn an_automatic_update_refuses_a_release_that_carries_another_root() {
    let rotated = channel_root_naming(2, &keys().root, &keys().next_targets, &[&keys().root]);
    let two = Assembled::new(
        "0.2.0+bbbbbbbbbbbb",
        2,
        kr_protocol::update::CompatibilityLevel::of(PACKAGE_VERSION),
        &rotated,
    );

    // The control is over, and its place with it, before the next host takes one: the places a
    // suite has are few, and a case that holds two while others wait for one can wait for ever.
    {
        let control = installed();
        let (output, said) = explicit(&control, &packed(&control, &two));
        assert!(output.status.success(), "{said} {}", words(&output));
        assert_eq!(
            control.store.current().expect("reads"),
            Some(two.name().clone())
        );
    }

    let host = installed();
    let (output, _) = automatic(&host, &packed(&host, &two));
    assert_eq!(
        output.status.code(),
        Some(1),
        "a release the guard refuses is exit 1, as it was: {}",
        words(&output)
    );
    assert!(
        words(&output).contains("update channel root"),
        "{}",
        words(&output)
    );
    assert_not_admitted(&host, &two);
    assert!(automatic_log(&host).contains(" failed "));
}

/// KR-REQ-26.09: a release that no longer lists a public major the current release lists is taken
/// by the update a person runs, and not by an automatic one.
#[cfg(not(windows))]
#[test]
fn an_automatic_update_refuses_a_release_that_drops_a_public_major() {
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2).listing_public_majors(&[2]);

    {
        let control = installed();
        let (output, said) = explicit(&control, &packed(&control, &two));
        assert!(output.status.success(), "{said} {}", words(&output));
    }

    let host = installed();
    let (output, _) = automatic(&host, &packed(&host, &two));
    assert!(!output.status.success(), "{}", words(&output));
    assert!(
        words(&output).contains("public major"),
        "{}",
        words(&output)
    );
    assert_not_admitted(&host, &two);
}

/// KR-REQ-26.09: after a rollback the release the host went back from is not one an automatic
/// update takes, nor is any release that is not above it; one that is above it is taken. The update
/// a person runs is as it was.
#[cfg(not(windows))]
#[test]
fn an_automatic_update_takes_only_a_release_above_the_one_the_host_rolled_back_from() {
    let host = installed();
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let archive_two = packed(&host, &two);
    let (output, said) = explicit(&host, &archive_two);
    assert!(output.status.success(), "{said} {}", words(&output));
    let (output, said) = host.kr_json(&["host", "rollback", "--json"]);
    assert!(output.status.success(), "{said} {}", words(&output));
    assert_eq!(
        host.store.current().expect("reads"),
        Some(first().name().clone())
    );

    // The release the host went back from, and one that is not above it, either.
    let (output, _) = automatic(&host, &archive_two);
    assert!(!output.status.success(), "{}", words(&output));
    assert!(words(&output).contains("rolled back"), "{}", words(&output));
    let level = kr_protocol::update::CompatibilityLevel::of(PACKAGE_VERSION);
    let between = Assembled::new("0.1.5+dddddddddddd", 2, level, the_root());
    let (output, _) = automatic(&host, &packed(&host, &between));
    assert!(!output.status.success(), "{}", words(&output));
    assert_eq!(
        host.store.current().expect("reads"),
        Some(first().name().clone())
    );
    assert!(!host.store.release_directory(between.name()).exists());

    // One above it is taken.
    let three = Assembled::at_this_level("0.3.0+cccccccccccc", 3);
    let (output, said) = automatic(&host, &packed(&host, &three));
    assert!(output.status.success(), "{said} {}", words(&output));
    assert_eq!(
        host.store.current().expect("reads"),
        Some(three.name().clone())
    );
}

/// KR-REQ-26.09: an update does nothing unless this `kr` is of the release that is current, because
/// a newer release may be current already. The update a person runs says so and fails; an automatic
/// one skips, ends with success and says why.
#[cfg(not(windows))]
#[test]
fn an_automatic_update_run_by_a_stale_kr_skips_and_succeeds() {
    let host = installed();
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let (output, said) = explicit(&host, &packed(&host, &two));
    assert!(output.status.success(), "{said} {}", words(&output));
    let three = Assembled::at_this_level("0.3.0+cccccccccccc", 3);
    let archive_three = packed(&host, &three);
    let stale = host.program(first().name(), Program::Kr);

    let (output, said) = automatic_with(&host, &stale, &archive_three);
    assert!(output.status.success(), "{said} {}", words(&output));
    assert!(
        said["skipped"]
            .as_str()
            .is_some_and(|why| why.contains("current release")),
        "{said}"
    );
    assert_eq!(
        host.store.current().expect("reads"),
        Some(two.name().clone())
    );

    let output = host.run(
        &stale,
        &[
            "host",
            "update",
            "--archive",
            &archive_three.display().to_string(),
        ],
    );
    assert!(!output.status.success(), "{}", words(&output));
    assert!(words(&output).contains("run"), "{}", words(&output));
    assert_eq!(
        host.store.current().expect("reads"),
        Some(two.name().clone())
    );
}

/// KR-REQ-26.09: an update that finds another running waits without touching the store: the update
/// a person runs exits 9 with the words it had. The automatic one says that it is the automatic
/// update that did nothing, and succeeds: nobody reads an exit 9 when a scheduler runs it.
#[cfg(not(windows))]
#[test]
fn an_update_that_finds_another_running_waits_and_the_automatic_one_says_so() {
    let host = installed();
    let archive = packed(&host, &Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2));
    let _running = host
        .store
        .try_lock_update()
        .expect("the update lock")
        .expect("nothing else updates");

    let (output, said) = automatic(&host, &archive);
    assert!(output.status.success(), "{said} {}", words(&output));
    assert!(
        said["skipped"]
            .as_str()
            .is_some_and(|why| why.contains("automatic update")),
        "{said}"
    );
    assert!(automatic_log(&host).contains(" waits "));
    let (output, _) = explicit(&host, &archive);
    assert_eq!(output.status.code(), Some(9), "{}", words(&output));
    assert!(
        words(&output).contains("run kr host update again once it has finished"),
        "{}",
        words(&output)
    );
}

/* -------------------------------------------------------------------------------------------- */
/* The update channel                                                                            */
/* -------------------------------------------------------------------------------------------- */

/// A host on the first release, whose configuration document names a channel that publishes
/// `offered`.
fn channel_host(offered: &[&Assembled]) -> (Host, ChannelServer) {
    let host = installed();
    let files = host.scratch("channel");
    publish_channel(&files, offered, 1, FAR);
    let server = ChannelServer::start(&files);
    choose_channel(&host, &server.address());
    (host, server)
}

/// `kr host update` with no archive, which reads the channel, with `more` after it.
fn from_channel(host: &Host, more: &[&str]) -> (Output, Value) {
    let mut arguments = vec!["host", "update"];
    arguments.extend(more);
    arguments.push("--json");
    host.kr_json(&arguments)
}

/// Where the channel's file for `release` is.
fn channel_archive(host: &Host, release: &Assembled) -> PathBuf {
    host.scratch("channel").join("targets").join(format!(
        "kalareach-{}-{}.tar.gz",
        kr_cli::update::release::this_target(),
        release.name()
    ))
}

/// Asserts that the staging area holds nothing: what a read of the channel made is gone.
fn assert_staging_is_empty(host: &Host) {
    let left: Vec<_> = std::fs::read_dir(host.store.staging())
        .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
        .unwrap_or_default();
    assert!(left.is_empty(), "the staging area holds {left:?}");
}

/// KR-REQ-26.09: the release the channel publishes above the current one is read, checked and
/// installed as the release of an archive is, and the newest metadata the channel served is kept.
#[cfg(not(windows))]
#[test]
fn a_newer_release_is_read_from_the_channel_and_installed() {
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let (host, _server) = channel_host(&[&first(), &two]);
    let (output, said) = from_channel(&host, &[]);
    assert!(output.status.success(), "{said} {}", words(&output));
    assert_eq!(said["target"], "0.2.0+bbbbbbbbbbbb", "{said}");
    assert_eq!(
        host.store.current().expect("reads"),
        Some(two.name().clone())
    );
    assert!(
        host.store
            .root()
            .join("channel")
            .join("timestamp.json")
            .is_file(),
        "the newest metadata the channel served is kept"
    );
    assert_staging_is_empty(&host);
}

/// KR-REQ-26.09: a channel that offers nothing above the current release costs no release's
/// download.
#[cfg(not(windows))]
#[test]
fn a_channel_with_nothing_newer_has_no_release_read() {
    let (host, server) = channel_host(&[&first()]);
    let (output, said) = from_channel(&host, &["--automatic"]);
    assert!(output.status.success(), "{said} {}", words(&output));
    assert_eq!(said["source"], said["target"], "{said}");
    assert!(!server.asked_for_a_release(), "no release was asked for");
    assert_staging_is_empty(&host);
}

/// KR-REQ-26.09: a release shorter than the length the channel signed for it is refused though its
/// digest is the file's own: the stream's length is the signed one, whatever the library found of
/// the digest.
#[cfg(not(windows))]
#[test]
fn a_release_shorter_than_its_signed_length_is_refused() {
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let host = installed();
    let files = host.scratch("channel");
    let mut claims = Signed::honest(&two);
    claims.claims_more = 100;
    publish_entries(&files, &[claims], 1, FAR);
    let server = ChannelServer::start(&files);
    choose_channel(&host, &server.address());
    let (output, _) = from_channel(&host, &[]);
    assert!(
        words(&output).contains("served less than it signed"),
        "{}",
        words(&output)
    );
    assert!(!output.status.success());
    assert_not_admitted(&host, &two);
    assert_staging_is_empty(&host);
}

/// KR-REQ-26.09: a release that is not what the channel signed, by one byte or by more bytes than
/// its length, is refused, and nothing of it is admitted or left.
#[cfg(not(windows))]
#[test]
fn a_release_that_is_not_what_the_channel_signed_is_refused() {
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let (host, _server) = channel_host(&[&two]);
    let archive = channel_archive(&host, &two);
    let signed = std::fs::read(&archive).expect("the archive");

    let mut changed = signed.clone();
    let last = changed.len() - 1;
    changed[last] ^= 1;
    std::fs::write(&archive, &changed).expect("written");
    let (output, _) = from_channel(&host, &[]);
    assert!(
        words(&output).contains("its digest differs"),
        "{}",
        words(&output)
    );
    assert!(!output.status.success());
    assert_not_admitted(&host, &two);
    assert_staging_is_empty(&host);

    let mut longer = signed;
    longer.extend_from_slice(&[0u8; 4096]);
    std::fs::write(&archive, &longer).expect("written");
    let (output, _) = from_channel(&host, &[]);
    assert!(
        words(&output).contains("more than it signed"),
        "{}",
        words(&output)
    );
    assert!(!output.status.success());
    assert_not_admitted(&host, &two);
    assert_staging_is_empty(&host);
}

/// KR-REQ-26.09: metadata that has expired is not read for a release.
#[test]
fn a_channel_whose_metadata_has_expired_gives_no_release() {
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let (host, server) = channel_host(&[&two]);
    publish_channel(&host.scratch("channel"), &[&two], 1, "2020-01-01T00:00:00Z");
    let (output, _) = from_channel(&host, &[]);
    assert!(
        words(&output).contains("has expired")
            && words(&output).contains("clock")
            && words(&output).contains("--archive"),
        "{}",
        words(&output)
    );
    assert!(!output.status.success());
    assert!(!server.asked_for_a_release());
    assert_not_admitted(&host, &two);
}

/// KR-REQ-26.09: metadata older than what the channel served before is refused by a later run: the
/// newest metadata is kept in the store between runs.
#[test]
fn a_channel_that_goes_back_to_older_metadata_is_refused_by_a_later_run() {
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let (host, server) = channel_host(&[&first()]);
    publish_channel(&host.scratch("channel"), &[&first()], 2, FAR);
    let (output, said) = from_channel(&host, &[]);
    assert!(output.status.success(), "{said} {}", words(&output));

    publish_channel(&host.scratch("channel"), &[&first(), &two], 1, FAR);
    let (output, _) = from_channel(&host, &[]);
    assert!(
        words(&output).contains("older than metadata it served before"),
        "{}",
        words(&output)
    );
    assert!(!output.status.success());
    assert!(!server.asked_for_a_release());
    assert_not_admitted(&host, &two);
}

/// KR-REQ-26.09: a channel whose root has moved on is refused before any release is read, whatever
/// it offers.
#[test]
fn a_channel_whose_root_has_moved_on_is_refused_before_a_release_is_read() {
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let (host, server) = channel_host(&[&two]);
    std::fs::write(
        host.scratch("channel").join("metadata").join("2.root.json"),
        channel_root(2, &keys().root, &[&keys().root]),
    )
    .expect("written");
    let (output, _) = from_channel(&host, &[]);
    assert!(
        words(&output).contains("root is not the one this host holds"),
        "{}",
        words(&output)
    );
    assert!(!output.status.success());
    assert!(!server.asked_for_a_release());
    assert_not_admitted(&host, &two);
}

/// KR-REQ-26.09: a channel that cannot be reached changes nothing.
#[test]
fn a_channel_that_cannot_be_reached_changes_nothing() {
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let (host, server) = channel_host(&[&two]);
    drop(server);
    let (output, _) = from_channel(&host, &[]);
    assert!(
        words(&output).contains("could not be read: it did not answer")
            && !words(&output).contains("not a file it has"),
        "{}",
        words(&output)
    );
    assert!(!output.status.success());
    assert_not_admitted(&host, &two);
    assert_staging_is_empty(&host);
}

/// KR-REQ-26.09: a channel that ends the connection part way through a release, or goes silent, is
/// given up on, and nothing of the release is admitted or left.
#[cfg(not(windows))]
#[test]
fn a_channel_that_stops_part_way_through_a_release_is_given_up_on() {
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let (host, server) = channel_host(&[&two]);

    server.serve(Serving::CutHalfway);
    let (output, _) = from_channel(&host, &[]);
    assert!(
        words(&output).contains("could not be read: its answer stopped before its end"),
        "{}",
        words(&output)
    );
    assert!(!output.status.success());
    assert_not_admitted(&host, &two);
    assert_staging_is_empty(&host);

    server.serve(Serving::StallHalfway);
    let (output, _) = host.kr_json_with(
        &[("KR_UPDATE_CHANNEL_IDLE_MS", std::ffi::OsStr::new("500"))],
        &["host", "update", "--json"],
    );
    assert!(
        words(&output).contains("could not be read")
            || words(&output).contains("stopped answering"),
        "{}",
        words(&output)
    );
    assert!(!output.status.success());
    assert_not_admitted(&host, &two);
    assert_staging_is_empty(&host);
}

/// KR-REQ-26.09: an answer to a request for metadata that is longer than metadata is allowed to be
/// is refused.
#[test]
fn metadata_longer_than_allowed_is_refused() {
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let (host, server) = channel_host(&[&two]);
    let timestamp = host
        .scratch("channel")
        .join("metadata")
        .join("timestamp.json");
    let mut padded = std::fs::read(&timestamp).expect("the timestamp");
    padded.extend(std::iter::repeat_n(b' ', 70_000));
    std::fs::write(&timestamp, padded).expect("written");
    let (output, _) = from_channel(&host, &[]);
    let said = words(&output);
    assert!(said.contains("longer than this host reads"), "{said}");
    assert!(!output.status.success());
    assert!(!server.asked_for_a_release());
    assert_not_admitted(&host, &two);
}

/// KR-REQ-26.09: a targets document that the channel honestly signs, with its length in the signed
/// snapshot, and that is longer than an answer to a request for metadata may be, passes the update
/// library, which takes the signed length for it, and is refused by this host's own cap. The
/// words say that the channel is at fault, an automatic run ends with exit 1 and not as a skip, no
/// release is asked for, and nothing of the channel is kept.
#[cfg(not(windows))]
#[test]
fn a_signed_targets_document_longer_than_allowed_is_refused_and_nothing_is_kept() {
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let mut padded = Signed::honest(&two);
    padded.padding = 70_000;
    let (host, server) = channel_host_of(&[padded]);
    for more in [&["--automatic"][..], &[][..]] {
        let (output, _) = from_channel(&host, more);
        assert_eq!(
            output.status.code(),
            Some(1),
            "{more:?}: {}",
            words(&output)
        );
        assert!(
            words(&output).contains("longer than this host reads"),
            "{more:?}: {}",
            words(&output)
        );
    }
    assert!(!server.asked_for_a_release());
    let kept: Vec<_> = std::fs::read_dir(host.store.root().join("channel"))
        .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
        .unwrap_or_default();
    assert!(kept.is_empty(), "nothing of the channel was kept: {kept:?}");
    assert_not_admitted(&host, &two);
    assert_staging_is_empty(&host);
    assert!(automatic_log(&host).contains(" failed "));
}

/// KR-REQ-26.09: what a read of the channel that ended without cleaning up left in the staging area
/// is removed by the next update, which holds the update lock.
#[test]
fn what_an_earlier_read_of_the_channel_left_is_removed() {
    let (host, _server) = channel_host(&[&first()]);
    let left = host.store.staging().join("0123456789abcdef.channel");
    std::fs::create_dir_all(left.join("channel")).expect("a folder");
    std::fs::write(left.join("release.tar.gz"), b"half").expect("written");
    let (output, said) = from_channel(&host, &[]);
    assert!(output.status.success(), "{said} {}", words(&output));
    assert!(!left.exists(), "the directory an earlier read left is gone");
    assert_staging_is_empty(&host);
}

/// KR-REQ-26.09: a temporary file that a write to the channel's record left when it was cut short,
/// and a file that a file manager adds, do not stop the channel from being read. The read goes on,
/// removes the temporary file (the update lock is held, so no write of the record is under way),
/// and leaves the other file alone and out of what it keeps.
#[cfg(not(windows))]
#[test]
fn a_temporary_file_in_the_channels_record_does_not_stop_the_channel_being_read() {
    let (host, _server) = channel_host(&[&first()]);
    let (output, said) = from_channel(&host, &["--automatic"]);
    assert!(output.status.success(), "{said} {}", words(&output));
    let record = host.store.root().join("channel");
    let temporary = record.join(".0123456789abcdef.tmp");
    let other = record.join(".DS_Store");
    std::fs::write(&temporary, b"half a file").expect("written");
    std::fs::write(&other, b"not the record's").expect("written");

    let (output, said) = from_channel(&host, &["--automatic"]);
    assert!(output.status.success(), "{said} {}", words(&output));
    assert!(!temporary.exists(), "the temporary file is removed");
    assert!(other.exists(), "a file that is no temporary one is left");
    assert!(
        record.join("timestamp.json").is_file(),
        "the record is as it was"
    );
    assert_staging_is_empty(&host);
}

/// KR-REQ-26.09: a proxy that asks for a login, which an update outside the control daemon cannot
/// give, is said to be the reason: the request went to the proxy and never to the channel, and
/// nothing is admitted or left.
#[cfg(not(windows))]
#[test]
fn a_proxy_that_asks_for_a_login_is_named_as_the_reason() {
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let (host, server) = channel_host(&[&two]);
    let proxy = AskingProxy::start();
    choose_channel_through(&host, &server.address(), &proxy.address());
    let (output, _) = from_channel(&host, &[]);
    let said = words(&output);
    assert!(said.contains("asks for a login"), "{said}");
    assert!(!output.status.success());
    assert!(
        proxy
            .requests()
            .iter()
            .any(|line| line.contains("/channel/metadata/")),
        "the request went to the proxy: {:?}",
        proxy.requests()
    );
    assert!(
        server.requests().is_empty(),
        "nothing reached the channel itself: {:?}",
        server.requests()
    );
    assert_not_admitted(&host, &two);
    assert_staging_is_empty(&host);

    // An automatic run refuses it too, with exit 1 and a line of its own in the log: the next run
    // meets the same proxy, so this is no skip to be tried again.
    let (output, _) = from_channel(&host, &["--automatic"]);
    assert_eq!(output.status.code(), Some(1), "{}", words(&output));
    assert!(
        words(&output).contains("asks for a login"),
        "{}",
        words(&output)
    );
    assert!(automatic_log(&host).contains(" failed "));
}

/// KR-REQ-26.09: a proxy that refuses the tunnel an `https` channel needs, because it asks for a
/// login, is named as the reason, for the update a person runs and for an automatic one: the
/// refusal reaches the client as an error before any answer, it is exit 1, and the command names
/// `--archive`. The proxy is asked for a tunnel and nothing reaches the channel.
#[cfg(not(windows))]
#[test]
fn a_proxy_that_refuses_the_tunnel_to_an_https_channel_is_named_as_the_reason() {
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let (host, server) = channel_host(&[&two]);
    let proxy = AskingProxy::start();
    choose_channel_through(&host, "https://updates.example/channel", &proxy.address());
    for more in [&[][..], &["--automatic"][..]] {
        let (output, _) = from_channel(&host, more);
        assert_eq!(
            output.status.code(),
            Some(1),
            "{more:?}: {}",
            words(&output)
        );
        assert!(
            words(&output).contains("asks for a login") && words(&output).contains("--archive"),
            "{more:?}: {}",
            words(&output)
        );
    }
    let asked = proxy.requests();
    assert!(
        asked.len() >= 2
            && asked
                .iter()
                .all(|line| line.starts_with("CONNECT updates.example:443")),
        "the proxy was asked for a tunnel each time: {asked:?}"
    );
    assert!(server.requests().is_empty(), "{:?}", server.requests());
    assert_not_admitted(&host, &two);
    assert_staging_is_empty(&host);
    assert!(automatic_log(&host).contains(" failed "));
}

/// KR-REQ-26.09: a release that the disk has no room for is refused before any of it is read.
#[cfg(not(windows))]
#[test]
fn a_release_the_disk_has_no_room_for_is_refused_before_it_is_read() {
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let (host, server) = channel_host(&[&two]);
    let (output, _) = host.kr_json_with(
        &[("KR_UPDATE_FREE_BYTES", std::ffi::OsStr::new("1000"))],
        &["host", "update", "--json"],
    );
    let said = words(&output);
    assert!(
        said.contains("has 1000 bytes free") && said.contains("staging the release needs"),
        "{said}"
    );
    assert!(!output.status.success());
    assert!(!server.asked_for_a_release(), "no release was asked for");
    assert_not_admitted(&host, &two);
    assert_staging_is_empty(&host);
}

/// KR-REQ-26.09: a release that arrives a little at a time, so that the channel is never silent, is
/// given up on when it has taken longer than the total a release may take.
#[cfg(not(windows))]
#[test]
fn a_release_that_takes_longer_than_the_total_allowed_is_given_up_on() {
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let (host, server) = channel_host(&[&two]);
    server.serve(Serving::Trickle);
    let (output, _) = host.kr_json_with(
        &[("KR_UPDATE_CHANNEL_ARCHIVE_MS", std::ffi::OsStr::new("1000"))],
        &["host", "update", "--json"],
    );
    let said = words(&output);
    assert!(said.contains("did not arrive in time"), "{said}");
    assert!(!output.status.success());
    assert!(server.asked_for_a_release(), "the release was being read");
    assert_not_admitted(&host, &two);
    assert_staging_is_empty(&host);
}

/// KR-REQ-26.09: a check over the channel reads the release and checks it, and changes nothing of
/// the host: the update that follows it installs the release.
#[cfg(not(windows))]
#[test]
fn a_check_over_the_channel_reads_the_release_and_installs_nothing() {
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let (host, server) = channel_host(&[&first(), &two]);
    let (output, said) = from_channel(&host, &["--check"]);
    assert!(output.status.success(), "{said} {}", words(&output));
    assert_eq!(said["checked_only"], true, "{said}");
    assert_eq!(said["target"], two.name().as_str(), "{said}");
    assert!(
        server.asked_for_a_release(),
        "the release was read to be checked"
    );
    assert!(
        !host.store.release_directory(two.name()).exists(),
        "a check admits nothing into the store"
    );
    assert_not_admitted(&host, &two);
    assert_staging_is_empty(&host);

    let (output, said) = from_channel(&host, &[]);
    assert!(output.status.success(), "{said} {}", words(&output));
    assert_eq!(said["checked_only"], false, "{said}");
    assert_eq!(
        host.store.current().expect("reads"),
        Some(two.name().clone())
    );
}

/// KR-REQ-26.09: an update an earlier run left part way, before its switch, is settled first, with
/// no network: the channel is out of reach, the update says so, and the daemon the earlier update
/// stopped is started again from the release still current all the same.
// A Windows host starts its daemon again by the environment's task, which this case does not
// register.
#[cfg(not(windows))]
#[tokio::test(flavor = "multi_thread")]
async fn an_update_left_part_way_is_settled_while_the_channel_is_out_of_reach() {
    let host = Host::bare();
    let one = first();
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    host.install(&one);
    host.put(&two);
    // What a run that stopped while it handed the daemon over leaves: nothing running, `current`
    // still on the source, and the update recorded as handing over.
    host.write_record(&serde_json::json!({
        "format": EARLIER_RECORD_FORMAT,
        "update": {
            "source": one.name().as_str(),
            "target": two.name().as_str(),
            "state": "handing_over",
            "restarts": [host.restart()],
        },
    }));
    let files = host.scratch("channel");
    publish_channel(&files, &[&one, &two], 1, FAR);
    let server = ChannelServer::start(&files);
    choose_channel(&host, &server.address());
    drop(server);

    let (output, _) = from_channel(&host, &[]);
    assert!(
        words(&output).contains("could not be read"),
        "{}",
        words(&output)
    );
    assert!(!output.status.success());
    let record = host.record();
    assert!(
        record["update"].is_null(),
        "the earlier update settled: {record}"
    );
    assert_eq!(
        host.daemon_build().await,
        format!("kr-controller/{}", one.name()),
        "the daemon it stopped was started again from the release still current"
    );
    assert_eq!(
        host.store.current().expect("reads"),
        Some(one.name().clone())
    );
    assert_staging_is_empty(&host);
}

/// KR-REQ-26.09: an entry of a channel is a release for this host only when its file's name, the
/// release it signs, its sequence and its platform agree, and are not the current release's: the
/// entries that disagree, and the one that names the release this host runs under a higher
/// sequence, are passed over whatever sequence they carry, and the one that agrees is taken.
#[cfg(not(windows))]
#[test]
fn an_entry_whose_name_sequence_or_platform_disagrees_is_not_a_release_for_this_host() {
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let platform = kr_cli::update::release::this_target();
    let named_elsewhere = Signed {
        file: format!("kalareach-{platform}-0.9.0+999999999999.tar.gz"),
        release: "0.3.0+cccccccccccc".to_owned(),
        sequence: 3,
        platform: platform.to_owned(),
        archive: &two,
        claims_more: 0,
        padding: 0,
    };
    let for_another_platform = Signed {
        file: "kalareach-another-platform-0.4.0+dddddddddddd.tar.gz".to_owned(),
        release: "0.4.0+dddddddddddd".to_owned(),
        sequence: 4,
        platform: "another-platform".to_owned(),
        archive: &two,
        claims_more: 0,
        padding: 0,
    };
    let not_newer = Signed {
        file: format!("kalareach-{platform}-0.5.0+eeeeeeeeeeee.tar.gz"),
        release: "0.5.0+eeeeeeeeeeee".to_owned(),
        sequence: 1,
        platform: platform.to_owned(),
        archive: &two,
        claims_more: 0,
        padding: 0,
    };
    let current = first();
    let already_current = Signed {
        file: format!("kalareach-{platform}-{}.tar.gz", current.name()),
        release: current.name().to_string(),
        sequence: 5,
        platform: platform.to_owned(),
        archive: &two,
        claims_more: 0,
        padding: 0,
    };
    let host = installed();
    let files = host.scratch("channel");
    publish_entries(
        &files,
        &[
            named_elsewhere,
            for_another_platform,
            not_newer,
            already_current,
        ],
        1,
        FAR,
    );
    let server = ChannelServer::start(&files);
    choose_channel(&host, &server.address());

    let (output, said) = from_channel(&host, &["--automatic"]);
    assert!(output.status.success(), "{said} {}", words(&output));
    assert_eq!(said["source"], said["target"], "nothing is offered: {said}");
    assert!(!server.asked_for_a_release(), "no release was asked for");

    // The entry that agrees is taken, though each of the others carries a higher sequence.
    publish_entries(
        &files,
        &[
            Signed::honest(&two),
            Signed {
                file: format!("kalareach-{platform}-0.9.0+999999999999.tar.gz"),
                release: "0.3.0+cccccccccccc".to_owned(),
                sequence: 3,
                platform: platform.to_owned(),
                archive: &two,
                claims_more: 0,
                padding: 0,
            },
        ],
        2,
        FAR,
    );
    let (output, said) = from_channel(&host, &[]);
    assert!(output.status.success(), "{said} {}", words(&output));
    assert_eq!(said["target"], two.name().as_str(), "{said}");
    assert_eq!(
        host.store.current().expect("reads"),
        Some(two.name().clone())
    );
    let asked = server.releases_asked_for();
    assert_eq!(asked.len(), 1, "one release was read: {asked:?}");
    assert!(
        percent_decoded(&asked[0]).ends_with(&Signed::honest(&two).file),
        "and it was the one that agrees: {asked:?}"
    );
}

/// A host on the first release whose channel publishes `entries` as they are given.
fn channel_host_of(entries: &[Signed<'_>]) -> (Host, ChannelServer) {
    let host = installed();
    let files = host.scratch("channel");
    publish_entries(&files, entries, 1, FAR);
    let server = ChannelServer::start(&files);
    choose_channel(&host, &server.address());
    (host, server)
}

/// KR-REQ-26.09: an entry that agrees with itself is still checked against the archive it names. A
/// signed archive of one release that stands under another release's entry, or another sequence,
/// is refused with exit 1 and nothing is admitted, though the entry's own name, release, sequence
/// and platform say the same and another release is offered as well.
#[cfg(not(windows))]
#[test]
fn an_archive_that_is_not_the_release_its_entry_lists_is_refused() {
    let platform = kr_cli::update::release::this_target();
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let three = Assembled::at_this_level("0.3.0+cccccccccccc", 3);
    let listing = |release: &str, sequence: u64| Signed {
        file: format!("kalareach-{platform}-{release}.tar.gz"),
        release: release.to_owned(),
        sequence,
        platform: platform.to_owned(),
        archive: &two,
        claims_more: 0,
        padding: 0,
    };
    let cases = [
        (
            "a release and a sequence the archive does not carry, with a third release offered",
            vec![listing("0.4.0+dddddddddddd", 100), Signed::honest(&three)],
        ),
        (
            "another release under the archive's own sequence",
            vec![listing("0.4.0+dddddddddddd", 2)],
        ),
        (
            "the archive's own release under another sequence",
            vec![listing("0.2.0+bbbbbbbbbbbb", 100)],
        ),
    ];
    for (what, entries) in cases {
        for more in [&["--automatic"][..], &[][..]] {
            let (host, _server) = channel_host_of(&entries);
            let (output, _) = from_channel(&host, more);
            assert_eq!(output.status.code(), Some(1), "{what}: {}", words(&output));
            assert!(
                words(&output).contains("is not the one it listed"),
                "{what}: {}",
                words(&output)
            );
            assert_not_admitted(&host, &two);
            assert_not_admitted(&host, &three);
            assert_staging_is_empty(&host);
        }
    }
}

/// KR-REQ-26.09: the release taken is chosen among the entries the update library serves, one for
/// each name: the top role's entry for a name a delegated role lists again is the entry that
/// counts, in the choice as in the check of the archive. A delegated role that lists the older
/// release at a higher sequence does not turn the choice to it, and the newest release is taken,
/// for the update a person runs and for an automatic one.
#[cfg(not(windows))]
#[test]
fn an_entry_a_delegated_role_lists_again_does_not_change_the_release_that_is_taken() {
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let three = Assembled::at_this_level("0.3.0+cccccccccccc", 3);
    for more in [&[][..], &["--automatic"][..]] {
        let host = installed();
        let files = host.scratch("channel");
        publish_entries_and_role(
            &files,
            &[Signed::honest(&two), Signed::honest(&three)],
            &[Signed {
                sequence: 100,
                ..Signed::honest(&two)
            }],
            1,
            FAR,
        );
        let server = ChannelServer::start(&files);
        choose_channel(&host, &server.address());

        let (output, said) = from_channel(&host, more);
        assert!(
            output.status.success(),
            "{more:?}: {said} {}",
            words(&output)
        );
        assert_eq!(
            said["target"],
            three.name().as_str(),
            "{more:?}: the newest release is taken: {said}"
        );
        assert_eq!(
            host.store.current().expect("reads"),
            Some(three.name().clone())
        );
        let asked = server.releases_asked_for();
        assert_eq!(asked.len(), 1, "{more:?}: one release was read: {asked:?}");
        assert!(
            percent_decoded(&asked[0]).ends_with(&Signed::honest(&three).file),
            "{more:?}: and it was the newest: {asked:?}"
        );
        assert!(
            !host.store.release_directory(two.name()).exists(),
            "{more:?}: the older release was not admitted into the store"
        );
        assert_staging_is_empty(&host);
    }
}

/// KR-REQ-26.09: a proxy that asks for a login at the request for the release, after it passed the
/// channel's metadata on, is named as the reason as it is where it asks at the metadata: exit 1 for
/// the update a person runs and for an automatic one, the proxy's reason and the `--archive`
/// remedy in the words, a `failed` line in the log, and nothing admitted or left.
#[cfg(not(windows))]
#[test]
fn a_proxy_that_asks_for_a_login_at_the_release_is_named_as_the_reason() {
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let (host, server) = channel_host(&[&two]);
    let proxy = AskingProxy::passing_metadata_to(server.port);
    choose_channel_through(&host, &server.address(), &proxy.address());
    for more in [&[][..], &["--automatic"][..]] {
        let (output, _) = from_channel(&host, more);
        assert_eq!(
            output.status.code(),
            Some(1),
            "{more:?}: {}",
            words(&output)
        );
        assert!(
            words(&output).contains("asks for a login") && words(&output).contains("--archive"),
            "{more:?}: {}",
            words(&output)
        );
        assert_not_admitted(&host, &two);
        assert_staging_is_empty(&host);
    }
    assert!(
        proxy
            .requests()
            .iter()
            .any(|line| line.contains("/channel/targets/")),
        "the request for the release went to the proxy: {:?}",
        proxy.requests()
    );
    assert!(
        server
            .requests()
            .iter()
            .all(|path| !path.contains("/targets/")),
        "the release was never asked of the channel itself: {:?}",
        server.requests()
    );
    assert!(automatic_log(&host).contains(" failed "));
}

/// KR-REQ-26.09: a proxy that asks for a login only at the request for a next version of the root,
/// which the library takes as the end of the chain of roots and goes on from, is not the reason for
/// a release that is not what the channel signed: the release's own failure is the words, with
/// exit 1, for the update a person runs and for an automatic one.
#[cfg(not(windows))]
#[test]
fn a_login_the_library_goes_past_does_not_name_the_failure_of_the_release() {
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let (host, server) = channel_host(&[&two]);
    let archive = channel_archive(&host, &two);
    let mut changed = std::fs::read(&archive).expect("the archive");
    let last = changed.len() - 1;
    changed[last] ^= 1;
    std::fs::write(&archive, &changed).expect("written");
    let proxy = AskingProxy::asking_only_for_a_next_root(server.port);
    choose_channel_through(&host, &server.address(), &proxy.address());
    for more in [&[][..], &["--automatic"][..]] {
        let (output, _) = from_channel(&host, more);
        assert_eq!(
            output.status.code(),
            Some(1),
            "{more:?}: {}",
            words(&output)
        );
        assert!(
            words(&output).contains("its digest differs")
                && !words(&output).contains("asks for a login"),
            "{more:?}: {}",
            words(&output)
        );
        assert_not_admitted(&host, &two);
        assert_staging_is_empty(&host);
    }
    assert!(
        proxy
            .requests()
            .iter()
            .any(|line| line.contains(".root.json")),
        "the request for a next root went to the proxy: {:?}",
        proxy.requests()
    );
    assert!(
        server.asked_for_a_release(),
        "the release was asked of the channel: {:?}",
        server.requests()
    );
}

/// KR-REQ-26.09: the same refusal at the request for a next root does not name a release the channel
/// does not serve either: the channel's error is the words. The update a person runs fails with
/// exit 1, and an automatic one ends with success, says why and writes a `skipped` line.
#[cfg(not(windows))]
#[test]
fn a_login_the_library_goes_past_does_not_name_an_error_at_the_release() {
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let (host, server) = channel_host(&[&two]);
    std::fs::remove_file(channel_archive(&host, &two)).expect("the archive is removed");
    let proxy = AskingProxy::asking_only_for_a_next_root(server.port);
    choose_channel_through(&host, &server.address(), &proxy.address());

    let (output, _) = from_channel(&host, &[]);
    assert_eq!(output.status.code(), Some(1), "{}", words(&output));
    assert!(
        words(&output).contains("answered with an error")
            && !words(&output).contains("asks for a login"),
        "{}",
        words(&output)
    );
    assert_not_admitted(&host, &two);
    assert_staging_is_empty(&host);

    let (output, said) = from_channel(&host, &["--automatic"]);
    assert!(output.status.success(), "{said} {}", words(&output));
    assert!(
        said["skipped"]
            .as_str()
            .is_some_and(|why| why.contains("answered with an error")),
        "{said}"
    );
    assert_not_admitted(&host, &two);
    assert_staging_is_empty(&host);
    assert!(automatic_log(&host).contains(" skipped "));
    assert!(
        proxy
            .requests()
            .iter()
            .any(|line| line.contains(".root.json")),
        "the request for a next root went to the proxy: {:?}",
        proxy.requests()
    );
}

/* -------------------------------------------------------------------------------------------- */
/* The automatic gate, the exit each end has, and the log                                         */
/* -------------------------------------------------------------------------------------------- */

/// The log in the store that each automatic run adds a line to.
const AUTOMATIC_LOG: &str = "automatic-update.log";

/// What the host's log of automatic updates holds.
fn automatic_log(host: &Host) -> String {
    std::fs::read_to_string(host.store.root().join(AUTOMATIC_LOG)).unwrap_or_default()
}

/// Writes a document at level 10 whose `updates` section holds `policy` and, when given, `source`,
/// as a hand-edit or an earlier release may leave it.
fn write_policy(host: &Host, policy: &str, source: Option<&str>) {
    let path = host.tree.environment().state_dir().join("config.json");
    std::fs::create_dir_all(path.parent().expect("a folder")).expect("a folder");
    let mut updates = serde_json::json!({ "policy": policy });
    if let Some(source) = source {
        updates["source"] = Value::from(source);
    }
    let document = serde_json::json!({ "level": 10, "updates": updates });
    std::fs::write(&path, serde_json::to_vec(&document).expect("a document")).expect("written");
    #[cfg(unix)]
    std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600))
        .expect("a mode");
}

/// KR-REQ-26.09: an automatic run does nothing, and succeeds with the reason said, where the
/// document does not choose automatic updates: no document, and a manual policy that names a
/// channel. It reads no channel and takes no archive, and it writes its line.
#[test]
fn an_automatic_run_where_the_policy_is_not_automatic_does_nothing_and_succeeds() {
    let host = installed();
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let archive = packed(&host, &two);
    let kr = host.store.stable(Program::Kr);

    let (output, said) = automatic_run(&host, &kr, &archive);
    assert!(output.status.success(), "{said} {}", words(&output));
    assert!(
        said["skipped"]
            .as_str()
            .is_some_and(|why| why.contains("update policy is manual")),
        "no document: {said}"
    );
    assert_not_admitted(&host, &two);

    write_policy(&host, "manual", Some(SOURCE));
    let (output, said) = automatic_run(&host, &kr, &archive);
    assert!(output.status.success(), "{said} {}", words(&output));
    assert!(
        said["skipped"]
            .as_str()
            .is_some_and(|why| why.contains("update policy is manual")),
        "a manual policy: {said}"
    );
    assert_not_admitted(&host, &two);

    let log = automatic_log(&host);
    assert_eq!(log.lines().count(), 2, "one line for each run: {log}");
    assert!(log.lines().all(|line| line.contains(" skipped ")), "{log}");
}

/// KR-REQ-26.09: a document that chooses `automatic` and names no channel is one the host's own
/// check refuses, so the automatic run cannot know what the host chose: it does nothing, and exits
/// 1 with the words of a document that cannot be used, which the next run says again until it is
/// put right.
#[test]
fn an_automatic_run_over_a_document_that_cannot_be_used_is_refused() {
    let host = installed();
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let archive = packed(&host, &two);
    write_policy(&host, "automatic", None);
    let (output, _) = automatic_run(&host, &host.store.stable(Program::Kr), &archive);
    assert_eq!(output.status.code(), Some(1), "{}", words(&output));
    assert!(
        words(&output).contains("configuration document cannot be used")
            && words(&output).contains("kr doctor"),
        "the refusal names the command that shows what is wrong: {}",
        words(&output)
    );
    assert_not_admitted(&host, &two);
    let log = automatic_log(&host);
    assert!(
        log.lines().count() == 1 && log.contains(" failed "),
        "{log}"
    );
}

/// KR-REQ-26.09: an automatic run where the policy is automatic reads the channel and switches to
/// what it offers, and its line says what it did. The update a person runs writes no line.
#[cfg(not(windows))]
#[test]
fn an_automatic_run_switches_to_what_the_channel_offers_and_logs_it() {
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let (host, _server) = channel_host(&[&first(), &two]);
    let (output, said) = from_channel(&host, &["--automatic"]);
    assert!(output.status.success(), "{said} {}", words(&output));
    assert_eq!(
        host.store.current().expect("reads"),
        Some(two.name().clone())
    );
    let log = automatic_log(&host);
    assert_eq!(log.lines().count(), 1, "{log}");
    let line = log.lines().next().expect("a line");
    let mut parts = line.split(' ');
    assert!(
        parts.next().is_some_and(|time| time.ends_with('Z')),
        "the time is UTC: {line}"
    );
    assert_eq!(
        parts.collect::<Vec<_>>()[..3],
        ["updated", first().name().as_str(), two.name().as_str()],
        "{line}"
    );

    let (host, _server) = channel_host(&[&first(), &two]);
    let (output, said) = from_channel(&host, &[]);
    assert!(output.status.success(), "{said} {}", words(&output));
    assert_eq!(automatic_log(&host), "", "a person's update writes no line");
}

/// KR-REQ-26.09: a channel that cannot be reached, or whose metadata has expired, ends an automatic
/// run with success and the reason said, and changes nothing; the update a person runs fails.
#[cfg(not(windows))]
#[test]
fn a_channel_out_of_reach_ends_an_automatic_run_with_success() {
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let (host, server) = channel_host(&[&two]);
    publish_channel(&host.scratch("channel"), &[&two], 1, "2020-01-01T00:00:00Z");
    let (output, said) = from_channel(&host, &["--automatic"]);
    assert!(output.status.success(), "{said} {}", words(&output));
    assert!(
        said["skipped"]
            .as_str()
            .is_some_and(|why| why.contains("has expired")),
        "{said}"
    );
    assert_not_admitted(&host, &two);

    drop(server);
    let (output, said) = from_channel(&host, &["--automatic"]);
    assert!(output.status.success(), "{said} {}", words(&output));
    assert!(
        said["skipped"]
            .as_str()
            .is_some_and(|why| why.contains("could not be read")),
        "{said}"
    );
    assert_not_admitted(&host, &two);
    assert_staging_is_empty(&host);

    let log = automatic_log(&host);
    assert_eq!(log.lines().count(), 2, "{log}");
    assert!(log.lines().all(|line| line.contains(" skipped ")), "{log}");
    let (output, _) = from_channel(&host, &[]);
    assert!(!output.status.success(), "the update a person runs fails");
}

/// KR-REQ-26.09: a release that is not what the channel signed ends an automatic run with exit 1,
/// as a release that a guard refuses does; nothing is admitted, and the line says it failed.
#[cfg(not(windows))]
#[test]
fn a_release_that_is_refused_ends_an_automatic_run_with_exit_1() {
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let (host, _server) = channel_host(&[&two]);
    let archive = channel_archive(&host, &two);
    let mut changed = std::fs::read(&archive).expect("the archive");
    let last = changed.len() - 1;
    changed[last] ^= 1;
    std::fs::write(&archive, &changed).expect("written");
    let (output, _) = from_channel(&host, &["--automatic"]);
    assert_eq!(output.status.code(), Some(1), "{}", words(&output));
    assert!(
        words(&output).contains("its digest differs"),
        "{}",
        words(&output)
    );
    assert_not_admitted(&host, &two);
    assert_staging_is_empty(&host);
    let log = automatic_log(&host);
    assert!(
        log.lines().count() == 1 && log.contains(" failed "),
        "{log}"
    );
}

/// KR-REQ-26.09: an automatic run is refused where a package manager installed the releases,
/// whatever the document says: that manager updates them.
#[cfg(unix)]
#[test]
fn an_automatic_run_is_refused_where_a_package_manager_installed_the_releases() {
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let (host, server) = channel_host(&[&first(), &two]);
    std::fs::write(host.store.root().join("installer"), "apt\n").expect("names an installer");
    let (output, _) = from_channel(&host, &["--automatic"]);
    assert_eq!(output.status.code(), Some(1), "{}", words(&output));
    assert!(
        words(&output).contains("update kr with that package manager")
            && words(&output).contains("--policy manual"),
        "{}",
        words(&output)
    );
    assert!(server.requests().is_empty(), "the channel was not read");
    assert_not_admitted(&host, &two);
}

/// KR-REQ-26.09: a manual policy is read before the kind of host is, so a run on a host a package
/// manager keeps does nothing and succeeds there too, and its words name the package manager as
/// the one that updates the releases, not a command that chooses automatic updates.
#[cfg(unix)]
#[test]
fn a_manual_run_on_a_host_a_package_manager_keeps_says_who_updates_it() {
    let host = installed();
    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    let archive = packed(&host, &two);
    std::fs::write(host.store.root().join("installer"), "apt\n").expect("names an installer");
    let (output, said) = automatic_run(&host, &host.store.stable(Program::Kr), &archive);
    assert!(output.status.success(), "{said} {}", words(&output));
    let why = said["skipped"].as_str().unwrap_or_default();
    assert!(
        why.contains("update policy is manual")
            && why.contains("package manager")
            && !why.contains("--policy automatic"),
        "{said}"
    );
    assert_not_admitted(&host, &two);
}

/// KR-REQ-26.09: the log is emptied before a run writes to it once it is longer than a megabyte.
#[cfg(not(windows))]
#[test]
fn the_log_of_automatic_updates_is_emptied_when_it_is_longer_than_a_megabyte() {
    let (host, _server) = channel_host(&[&first()]);
    let log = host.store.root().join(AUTOMATIC_LOG);
    let old_lines = "an earlier line\n".repeat(70_000);
    assert!(old_lines.len() > 1024 * 1024);
    std::fs::write(&log, old_lines).expect("a long log");
    let (output, said) = from_channel(&host, &["--automatic"]);
    assert!(output.status.success(), "{said} {}", words(&output));
    let kept = automatic_log(&host);
    assert_eq!(kept.lines().count(), 1, "only this run's line is left");
    assert!(!kept.contains("earlier"), "nothing of the old log is left");
    assert!(kept.contains(" current "), "{kept}");
}

/// KR-REQ-26.09: on Windows a link at the log's place is not written through: the file the link
/// names is left as it was, though the automatic run that the gate refuses there writes its line.
/// It ends early where the account holds no privilege to make a link.
#[cfg(windows)]
#[test]
fn the_log_of_automatic_updates_is_not_written_through_a_link_on_windows() {
    let host = installed();
    write_policy(&host, "automatic", Some(SOURCE));
    let elsewhere = host.scratch("elsewhere").join("kept.txt");
    std::fs::write(&elsewhere, "kept\n").expect("a file");
    let log = host.store.root().join(AUTOMATIC_LOG);
    if std::os::windows::fs::symlink_file(&elsewhere, &log).is_err() {
        return;
    }
    let output = host.run(
        &host.store.stable(Program::Kr),
        &["host", "update", "--automatic"],
    );
    assert_eq!(output.status.code(), Some(1), "{}", words(&output));
    assert_eq!(
        std::fs::read_to_string(&elsewhere).expect("the file"),
        "kept\n",
        "the file the link names was not written"
    );
}

/// KR-REQ-26.09: `kr host versions` says what the policy is and where the channel is, and names an
/// update the record holds unsettled.
#[test]
fn versions_says_the_policy_and_the_unsettled_update() {
    let host = installed();
    let (output, said) = host.kr_json(&["host", "versions", "--json"]);
    assert!(output.status.success(), "{said} {}", words(&output));
    assert_eq!(said["policy"], "manual", "{said}");
    assert_eq!(said["unsettled"], Value::Null, "{said}");
    let said = host.run(&host.store.stable(Program::Kr), &["host", "versions"]);
    assert!(
        words(&said).contains("updates.policy is manual"),
        "{}",
        words(&said)
    );

    choose_channel(&host, SOURCE);
    let (_, said) = host.kr_json(&["host", "versions", "--json"]);
    assert_eq!(said["policy"], "automatic", "{said}");
    assert_eq!(said["source"], SOURCE, "{said}");
    let said = host.run(&host.store.stable(Program::Kr), &["host", "versions"]);
    assert!(
        words(&said).contains("updates.policy is automatic") && words(&said).contains(SOURCE),
        "{}",
        words(&said)
    );

    // A host a package manager keeps refuses an automatic run whatever the document chose, and
    // says so where the policy is told.
    let installer = host.store.root().join("installer");
    std::fs::write(&installer, "apt\n").expect("names an installer");
    let said = host.run(&host.store.stable(Program::Kr), &["host", "versions"]);
    assert!(
        words(&said).contains("updates.policy is automatic")
            && words(&said).contains("runs no automatic update"),
        "{}",
        words(&said)
    );
    std::fs::remove_file(&installer).expect("the file goes");

    let two = Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2);
    host.put(&two);
    host.write_record(&serde_json::json!({
        "format": kr_cli::update::RECORD_FORMAT,
        "previous": null,
        "staged": two.name().as_str(),
        "update": {
            "source": first().name().as_str(),
            "target": two.name().as_str(),
            "state": "switched",
            "restarts": [],
        },
    }));
    let (_, said) = host.kr_json(&["host", "versions", "--json"]);
    assert_eq!(said["unsettled"]["target"], two.name().as_str(), "{said}");
    let said = host.run(&host.store.stable(Program::Kr), &["host", "versions"]);
    assert!(words(&said).contains("is not settled"), "{}", words(&said));
}
