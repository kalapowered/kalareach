//! `kr host update --policy`: choosing whether this host may switch itself to the releases an
//! update channel publishes.
//!
//! The host is assembled as the update suite assembles it: a store with one release current, whose
//! own `kr` runs. Turning the policy to automatic is a ceremony at a terminal outside every session
//! that ends with a typed word, so those cases run `kr` in a terminal window of their own; turning
//! it to manual is a restriction and runs with no terminal at all.

// The host and the releases come from the update suite's harness, which this file uses a part of.
#![allow(dead_code, unused_imports)]

mod stored_formats;
mod support;
#[path = "../../kr-controller/tests/teardown/mod.rs"]
mod teardown;

include!("support/update_harness.rs");

/// A loopback address, which `http` may name; the channel here is never read.
const SOURCE: &str = "http://127.0.0.1:8790/host";

/// A host whose current release is one `kr` runs as.
fn installed() -> Host {
    let host = Host::create();
    let one = Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1);
    host.put(&one);
    host.switch(one.name());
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

/// Choosing automatic is a ceremony at a terminal. A command with no terminal is refused, with
/// nothing written, before it asks anything.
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

/// The choice is refused before the person is asked for anything when it cannot be written: a
/// source that is not a channel address, or no source at all, or a source with the other policy.
/// Each refusal names what is wrong, and nothing is written.
#[test]
fn a_choice_that_cannot_be_written_is_refused_before_a_terminal_is_wanted() {
    let host = installed();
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

/// The policy is a mode of its own: it does not go with an archive or a check, the source goes with
/// it alone, and a policy that is neither of the two is refused by the parser, each in the words
/// of its own kind of refusal. The same command with none of that is taken.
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

/// Choosing automatic inside a session is refused: a session's agent could type the word, so the
/// choice is made at a terminal outside every one. Nothing is written.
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

/// A store a package manager filled is updated by it. Choosing automatic there is refused, naming
/// the package manager, before the person is asked for the word.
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

/// The person reads what automatic does and types the word. A word that is not it writes nothing;
/// the word writes the policy and the source, and the choice is reported with the document as its
/// source. No flag skips the question.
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
    assert_eq!(written["level"], 8, "{written}");

    // No flag stands for the word: a command that names none is still asked.
    let mut again = Window::run(&host, &arguments, &[]);
    again.wait_for("Type automatic to turn automatic updates on: ");
    again.type_line("no");
    assert_ne!(again.ended().0, 0);
}

/// Turning the policy to manual is a restriction: it asks for no terminal and no word, takes the
/// whole section out of the document, and so lets the document's level fall to what its other
/// sections need. Doing it again changes nothing.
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
    assert_eq!(document(&host).expect("written")["level"], 8);

    let output = kr(&host, &["host", "update", "--policy", "manual"]);
    assert!(output.status.success(), "{}", said(&output));
    assert_nothing_chosen(&host);
    let written = document(&host).expect("the document is still there");
    assert!(written.get("updates").is_none(), "{written}");
    assert!(
        written["level"].as_u64().is_some_and(|level| level < 8),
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

/// Automatic updates are not offered on Windows, where nothing of this release runs one: the
/// command says so in plain words, and writes nothing.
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
