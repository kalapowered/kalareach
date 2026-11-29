//! The forwarder acts only on a whole registration.
//!
//! The worker publishes a launch's registration by a rename, so a forwarder finds all of it or
//! nothing. These cases hold the forwarder to its half: whatever it finds before then, an empty
//! file or one cut short, it reads again rather than acts on, until its deadline. They read the
//! registration the way every program of the forwarder does, and a launch's files are real ones in
//! an owner-only directory, written the way the worker writes them. The one case about what the
//! forwarder presents runs the forwarder's own hook against a listener standing where the
//! registration says.

mod common;

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use common::{ATTEMPTS, LIVENESS, Placed, Reached, hook_reaching, read_line, run_with_input};
use kr_hook::registration::{Bridge, Endpoint, Paths, Registration, RegistrationError};

/// The private exchange, as the worker writes it for a launch.
const CREDENTIAL: &str = "0909090909090909090909090909090909090909090909090909090909090909";

/// How long a read that has to give up waits for a registration that does not become whole.
const DEADLINE: Duration = Duration::from_secs(1);

/// How long a case watches a read that must not end yet. A read looks again every few
/// milliseconds, so this covers many looks.
const WATCHED: Duration = Duration::from_millis(300);

/// A `SessionStart` payload as Claude Code writes it on a hook's standard input.
const SESSION_START: &[u8] = br#"{"session_id":"4d1c0a57-1b1e-4c3a-9d2e-6a0f0c5b7e11","transcript_path":"/tmp/t.jsonl","cwd":"/tmp","hook_event_name":"SessionStart","source":"startup"}"#;

/// A launch's runtime directory.
struct Launch {
    directory: PathBuf,
    // Declared last: the tree is removed after every field above has let go of its files.
    host: kr_ipc::testing::TempHost,
}

impl Launch {
    fn new() -> Self {
        let host = kr_ipc::testing::TempHost::create();
        // Short, because a socket path has a small bound on every Unix.
        let directory = host.root().join("l");
        kr_ipc::paths::create_private_directory(&directory).expect("a private directory");
        kr_ipc::paths::create_new_owner_only_file(
            &directory.join("credential"),
            CREDENTIAL.as_bytes(),
        )
        .expect("the credential is published");
        Self { directory, host }
    }

    fn registration(&self) -> PathBuf {
        self.directory.join("registration")
    }

    fn credential(&self) -> PathBuf {
        self.directory.join("credential")
    }

    fn paths(&self) -> Paths {
        Paths {
            registration: self.registration(),
        }
    }

    /// What a registration's `endpoint=` line says for an endpoint named `name`: a socket file in
    /// the launch's directory on Unix, and a pipe's full name on Windows.
    fn endpoint(&self, name: &str) -> String {
        if cfg!(windows) {
            format!(r"\\.\pipe\kr-hook-{name}")
        } else {
            self.directory
                .join(format!("{name}.sock"))
                .to_string_lossy()
                .into_owned()
        }
    }

    /// A whole registration, as the worker writes it, naming `endpoint` and this launch's
    /// credential file.
    fn whole(&self, endpoint: &str) -> String {
        whole(endpoint, &self.credential())
    }

    /// Writes the registration in place, the way a writer that is not whole-or-nothing does.
    fn write_in_place(&self, text: &str) {
        std::fs::write(self.registration(), text).expect("written");
    }

    /// Publishes the registration whole, the way the worker does.
    fn publish(&self, text: &str) {
        kr_ipc::paths::write_owner_only_file(&self.registration(), text.as_bytes())
            .expect("published");
    }

    /// Reads the registration as the forwarder does, waiting up to `within` for it.
    fn read(&self, within: Duration) -> Result<Registration, RegistrationError> {
        Registration::read(&self.paths(), within)
    }

    /// Starts a read on a thread of its own, so that the case can write the files while it waits.
    fn reading(&self, within: Duration) -> Reading {
        let (sender, done) = std::sync::mpsc::channel();
        let paths = self.paths();
        std::thread::spawn(move || {
            let _ = sender.send(Registration::read(&paths, within));
        });
        Reading { within, done }
    }
}

/// A read of a registration that is under way.
struct Reading {
    within: Duration,
    done: Receiver<Result<Registration, RegistrationError>>,
}

impl Reading {
    /// Fails the case when the read ends while the registration is `what`.
    fn is_still_waiting(&self, what: &str) {
        match self.done.recv_timeout(WATCHED) {
            Err(RecvTimeoutError::Timeout) => {}
            other => panic!("{what} is not the end of the wait: {other:?}"),
        }
    }

    /// How the read ended.
    fn ended(self) -> Result<Registration, RegistrationError> {
        self.done
            .recv_timeout(self.within + LIVENESS)
            .expect("the read outlived its deadline")
    }
}

/// A whole registration, as the worker writes it, naming `endpoint` and `credential`.
fn whole(endpoint: &str, credential: &Path) -> String {
    format!(
        "endpoint={endpoint}\nprofile=lp-1\ninstance=02020202-0202-0202-0202-020202020202\npid=1\nstart=1\n\
         credential={}\nframing=json_lines\n",
        credential.display()
    )
}

/// The endpoint a registration names, as the forwarder reads it.
fn parsed(endpoint: &str) -> Endpoint {
    Endpoint::parse(endpoint).expect("an endpoint the forwarder reads")
}

/// The hello the forwarder writes for a hook of Claude Code, from the registration it read.
fn hello(read: &Registration) -> serde_json::Value {
    let hello = read
        .hello(Bridge {
            application: "claude-code".into(),
            surface: "hook",
        })
        .expect("a hello");
    serde_json::from_slice(hello.expose()).expect("the hello is JSON")
}

/// KR-REQ-12.14: a registration the forwarder finds empty is read again, and once it is whole the
/// forwarder reads the endpoint it names and the launch's exchange.
#[test]
fn kr_req_12_14_an_empty_registration_is_read_again_until_it_is_whole() {
    let launch = Launch::new();
    let endpoint = launch.endpoint("e");
    launch.write_in_place("");
    let reading = launch.reading(LIVENESS);

    reading.is_still_waiting("an empty registration");

    launch.publish(&launch.whole(&endpoint));
    let read = reading.ended().expect("the whole registration is read");
    assert_eq!(read.endpoint, parsed(&endpoint));
    let said = hello(&read);
    assert_eq!(said["kr_hello"]["credential"], CREDENTIAL);
    assert_eq!(said["kr_hello"]["pid"], std::process::id());
}

/// KR-REQ-11.43, KR-REQ-12.14: a registration cut short is not acted on, even where what it
/// already says names an endpoint. Cut inside a line, whole lines short of the record, or with
/// every field but not the line break after the last, the forwarder waits; the endpoint it reads is
/// the one the whole registration names, and never the one the partial record named.
#[test]
fn kr_req_11_43_a_registration_cut_short_is_not_acted_on() {
    let launch = Launch::new();
    let decoy = launch.endpoint("d");
    let endpoint = launch.endpoint("e");
    launch.write_in_place(&format!("endpoint={decoy}\nprofile=lp"));
    let reading = launch.reading(LIVENESS);
    reading.is_still_waiting("a registration cut inside a line");

    let of_the_decoy = launch.whole(&decoy);
    launch.write_in_place(
        of_the_decoy
            .strip_suffix("framing=json_lines\n")
            .expect("the last line"),
    );
    reading.is_still_waiting("a registration whole lines short of the record");

    launch.write_in_place(
        of_the_decoy
            .strip_suffix('\n')
            .expect("the last line break"),
    );
    reading.is_still_waiting("a registration with every field and not the last line break");

    launch.publish(&launch.whole(&endpoint));
    let read = reading.ended().expect("the whole registration is read");
    assert_eq!(read.endpoint, parsed(&endpoint));
    assert_ne!(
        read.endpoint,
        parsed(&decoy),
        "the endpoint a partial record named is never the one read"
    );
    assert_eq!(hello(&read)["kr_hello"]["credential"], CREDENTIAL);
}

/// KR-REQ-12.14: a registration that never becomes whole ends the read at its deadline, with a
/// failure and a diagnostic, having read no endpoint.
#[test]
fn kr_req_12_14_a_registration_that_never_becomes_whole_ends_the_forwarder_at_its_deadline() {
    let launch = Launch::new();
    launch.write_in_place(&format!("endpoint={}\n", launch.endpoint("e")));
    let started = Instant::now();
    // Bounded, so a read that acts on the partial record and then waits on something else fails
    // this case rather than hanging it.
    let ended = launch.reading(DEADLINE).ended();
    let took = started.elapsed();
    let error = ended.expect_err("a registration that is never whole is never read");
    assert!(
        matches!(error, RegistrationError::Incomplete { .. }),
        "{error:?}"
    );
    assert!(took >= DEADLINE, "it waited out its deadline: {took:?}");
    assert!(
        error
            .to_string()
            .contains("was not a whole registration within"),
        "{error}"
    );
}

/// KR-REQ-05.09: the forwarder needs one variable. The credential it presents is the one in the
/// file its registration names, and a credential variable in the environment, which an application
/// may scrub or another process may set, is not read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kr_req_05_09_the_credential_is_the_one_the_registration_names() {
    let placed = Placed::new();
    let launch = Launch::new();
    let decoy = launch.directory.join("decoy");
    kr_ipc::paths::create_new_owner_only_file(
        &decoy,
        b"0505050505050505050505050505050505050505050505050505050505050505",
    )
    .expect("a decoy credential");
    let case = "a hook whose environment names a credential file of its own";
    let mut last = String::new();
    for attempt in 1..=ATTEMPTS {
        let Reached {
            mut stream,
            running,
            ..
        } = hook_reaching(
            &launch.directory,
            "e",
            case,
            |stand_in| {
                launch.publish(&launch.whole(&stand_in.address));
                let mut command = placed.command(&["claude-code", "hook"]);
                command
                    .env("KR_REGISTRATION", launch.registration())
                    .env("KR_CREDENTIAL", &decoy);
                tokio::task::spawn_blocking(move || run_with_input(command, SESSION_START))
            },
            |_| {},
        )
        .await;
        let line = read_line(&mut stream).await;
        drop(stream);
        let ran = running.await.expect("the hook ran");
        assert_eq!(ran.code, Some(0), "{case}, try {attempt}: {}", ran.stderr);
        if line.is_empty() {
            // The hook reached its worker and ended before it wrote a word: nothing was shown.
            assert!(
                kr_hook::hook::ran_out_of_its_deadline(&ran.stderr),
                "{case}, try {attempt}: the hook ended without a hello, and not by its deadline: {:?}",
                ran.stderr
            );
            last = ran.stderr;
            continue;
        }
        let said: serde_json::Value = serde_json::from_slice(&line).expect("the hello is JSON");
        assert_eq!(
            said["kr_hello"]["credential"], CREDENTIAL,
            "the exchange is the registration's own"
        );
        return;
    }
    panic!(
        "{case}: none of {ATTEMPTS} hooks said hello before its own deadline; the last said {last:?}"
    );
}

/// KR-REQ-05.09: a registration that names a credential file anywhere but its own directory, or
/// names none, is not one the worker wrote. The forwarder presents nothing from it and says why.
#[test]
fn kr_req_05_09_a_credential_outside_the_registration_s_directory_is_refused() {
    let launch = Launch::new();
    let endpoint = launch.endpoint("e");
    let elsewhere = launch.host.root().join("elsewhere");
    kr_ipc::paths::create_private_directory(&elsewhere).expect("a private directory");
    let foreign = elsewhere.join("credential");
    kr_ipc::paths::create_new_owner_only_file(&foreign, CREDENTIAL.as_bytes())
        .expect("a credential elsewhere");
    let unnamed = launch.whole(&endpoint).replace(
        &format!("credential={}\n", launch.credential().display()),
        "",
    );
    for (registration, why) in [
        (
            whole(&endpoint, &foreign),
            "a credential outside the registration's directory",
        ),
        (
            whole(&endpoint, Path::new("credential")),
            "a relative credential path",
        ),
    ] {
        launch.publish(&registration);
        let refusal = launch.read(DEADLINE).expect_err(why);
        assert!(
            refusal
                .to_string()
                .contains("not in the registration's own directory"),
            "{why}: {refusal}"
        );
        std::fs::remove_file(launch.registration()).expect("the registration is removed");
    }
    // A registration that names no credential file at all is not whole, and is waited on until
    // the deadline like any other that is not.
    assert!(!kr_hook::registration::whole(&unnamed));
}

/// KR-REQ-05.09: a credential beside the registration that is a link is not the worker's file,
/// wherever it points and however closed its target is: out of the registration's directory, or to
/// another file in it. The forwarder reads it through the registration's directory without
/// following it and presents nothing.
///
/// On Windows, an account that cannot make a link cannot set the case up. The case then says so
/// with a `skipped:` line and passes, unless `KR_REQUIRE_SYMBOLIC_LINKS=1` is set, which fails it.
#[test]
fn kr_req_05_09_a_credential_that_is_a_link_is_refused() {
    for leaves_the_directory in [true, false] {
        let launch = Launch::new();
        let endpoint = launch.endpoint("e");
        let target = if leaves_the_directory {
            let elsewhere = launch.host.root().join("target");
            kr_ipc::paths::create_private_directory(&elsewhere).expect("a private directory");
            elsewhere.join("credential")
        } else {
            launch.directory.join("credential.real")
        };
        kr_ipc::paths::create_new_owner_only_file(&target, CREDENTIAL.as_bytes())
            .expect("a closed credential the link points at");
        std::fs::remove_file(launch.credential()).expect("the launch's own credential is removed");
        // A link inside the directory is relative, the kind a directory handle would follow.
        let pointing_at = if leaves_the_directory {
            target.clone()
        } else {
            PathBuf::from("credential.real")
        };
        match link(&pointing_at, &launch.credential()) {
            Ok(()) => {}
            #[cfg(windows)]
            Err(error) if error.raw_os_error() == Some(PRIVILEGE_NOT_HELD) => {
                no_link_can_be_made(&error);
                return;
            }
            Err(error) => panic!("a link in its place: {error}"),
        }
        launch.publish(&launch.whole(&endpoint));

        let what = if leaves_the_directory {
            "a link out of the directory"
        } else {
            "a link inside the directory"
        };
        let refusal = launch.read(DEADLINE).expect_err(what);
        assert!(
            refusal.to_string().contains("could not be read"),
            "{what}: {refusal}"
        );
    }
}

/// Puts a link at `path` that points at `target`, which a relative target is read from the directory
/// the link is in.
#[cfg(unix)]
fn link(target: &Path, path: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, path)
}

/// Puts a link at `path` that points at `target`, which a relative target is read from the
/// directory the link is in. An account can make one if it holds the privilege to make links, as an
/// administrator's token does, or if Developer Mode is on, since `symlink_file` asks for a link that
/// needs no privilege. A standard account with neither fails with error 1314, which is the
/// account's limit and not the forwarder's.
#[cfg(windows)]
fn link(target: &Path, path: &Path) -> std::io::Result<()> {
    std::os::windows::fs::symlink_file(target, path)
}

/// The error that `link` returns on Windows for an account that holds no privilege to make a link
/// and has no Developer Mode.
#[cfg(windows)]
const PRIVILEGE_NOT_HELD: i32 = 1314;

/// Set to `1` by the run that has to show the credential case ran, which is the hosted Windows
/// job: its account can make a link, so a failure to make one fails the case there and does not
/// stand it down.
#[cfg(windows)]
const REQUIRE_LINKS: &str = "KR_REQUIRE_SYMBOLIC_LINKS";

/// Says that the credential case did not run because this account cannot make a link, or fails it
/// where [`REQUIRE_LINKS`] says the account can.
#[cfg(windows)]
fn no_link_can_be_made(error: &std::io::Error) {
    let required = std::env::var(REQUIRE_LINKS).is_ok_and(|value| value == "1");
    assert!(
        !required,
        "{REQUIRE_LINKS}=1 and this account cannot make a symbolic link: {error}"
    );
    eprintln!("skipped: this account cannot make a symbolic link, which this case needs: {error}");
}

/// The registration a worker of the release before this one wrote, as it wrote it: the forwarder of
/// this release reads it whole, and reads the release it names. It is a recorded file, not one this
/// build wrote, so a change to what the forwarder reads of a registration has to meet it.
#[cfg(unix)]
#[test]
fn the_registration_a_worker_of_the_release_before_wrote_is_read_whole_and_names_its_release() {
    const RECORDED: &str = include_str!("fixtures/registration-0.78.txt");

    assert!(
        kr_hook::registration::whole(RECORDED),
        "the recorded registration is a whole one"
    );
    let directory = kr_ipc::testing::TempHost::create();
    let registration = directory.root().join("registration");
    std::fs::write(&registration, RECORDED).expect("the recorded file");
    let paths = kr_hook::registration::Paths {
        registration: registration.clone(),
    };
    let release = kr_hook::registration::release_of(&paths, Duration::from_millis(250))
        .expect("read")
        .expect("it names a release");
    let before = kr_protocol::retained::RETAINED
        .iter()
        .max_by_key(|level| level.level)
        .expect("a level is retained");
    assert_eq!(
        Some(release.as_str()),
        before.record("release"),
        "the recorded registration names the release the newest retained level was cut from"
    );

    // A registration of a worker outside a store names none.
    let outside: String = RECORDED
        .lines()
        .filter(|line| !line.starts_with("release="))
        .map(|line| format!("{line}\n"))
        .collect();
    std::fs::write(&registration, outside).expect("a file");
    assert_eq!(
        kr_hook::registration::release_of(&paths, Duration::from_millis(250)).expect("read"),
        None
    );
}

/// The hello this forwarder writes has the members the recorded one of the release before it had,
/// and no other: the worker of either release reads the forwarder of the other, so what a hello
/// carries is the same set. The process this test runs as stands in for the forwarder, and the
/// values of the recorded frame are replaced by this process's own.
#[cfg(unix)]
#[test]
fn the_hello_this_forwarder_writes_has_the_members_of_the_one_the_release_before_wrote() {
    const RECORDED: &str = include_str!("../../kr-worker/tests/fixtures/bridge-hello-0.78.json");

    let launch = Launch::new();
    launch.publish(&launch.whole("/run/kr/e/p.sock"));
    let written = hello(&launch.read(DEADLINE).expect("a whole registration"));
    let recorded: serde_json::Value = serde_json::from_str(RECORDED).expect("JSON");
    let members = |value: &serde_json::Value| -> Vec<String> {
        value["kr_hello"]
            .as_object()
            .expect("a hello")
            .keys()
            .cloned()
            .collect()
    };
    assert_eq!(members(&written), members(&recorded));
    assert_eq!(
        written["kr_hello"]["bridge"],
        recorded["kr_hello"]["bridge"]
    );
    assert_eq!(
        written["kr_hello"]["headers"],
        recorded["kr_hello"]["headers"]
    );
}
