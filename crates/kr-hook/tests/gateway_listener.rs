//! What a launch publishes of the worker's local listener, against a real launch.
//!
//! Each case starts a backend through the worker's own command backends, as a session does, and
//! launches the Codex stand-in as the terminal, which runs through the gateway with a server of its
//! own. It then reads what the product printed, handed out, passed as arguments or told a client of
//! that launch, and looks for the launch's credential in it. The stand-in is built by the workspace
//! (`cargo build -p kr-codex-stand-in` for a package-scoped run). A case reads the arguments (and,
//! on Linux, the environment) of the processes the launch started, each by its process number and
//! never from a listing of every process, and the launch's processes are ended when the case ends.
//! A runner that gives the suite a process namespace of its own keeps that to the suite's own
//! processes; a runner without one has the same reads.

#![cfg(unix)]

mod common;

use std::os::unix::fs::{FileTypeExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use common::LIVENESS;
use common::client_state;
use common::credential::{LaunchCredential, PART, shown, shown_bytes};
use common::gateway::{COMMAND, Gateway, Launched, Ledger, directory_of, eventually};
use common::session::session;
use kr_protocol::identity::ProcessStartIdentity;
#[cfg(target_os = "linux")]
use kr_protocol::identity::ProcessStartSource;
use kr_protocol::ids::ApplicationInstanceId;
use kr_protocol::root::CommandBackend;

/// A launch that is up: the terminal has run its turn through the gateway and stays connected, and
/// the server's command is running.
struct Up {
    launched: Launched,
    answer: CommandBackend,
    credential: LaunchCredential,
    /// The folder of the record that lists what the worker's own places created for this launch.
    created: PathBuf,
    // Declared last: the shell's backends end what is left once the launch has let go.
    shell: Gateway,
}

fn up() -> Up {
    up_in(Gateway::new())
}

/// The same launch, in a session the caller built.
fn up_in(shell: Gateway) -> Up {
    let created = shell.placed.host.root().join("created");
    std::fs::create_dir(&created).expect("the folder of the creation record");
    shell
        .runtime
        .block_on(async { kr_ipc::testing::created::begin(&created) })
        .expect("the creation record begins on the shell's runtime");
    let answer = shell
        .establish(&["codex"])
        .expect("a backend is established");
    let mut launched = shell.launch(
        &answer,
        "up",
        &[("STAND_IN", "stay"), ("STAND_IN_COMMAND", COMMAND)],
    );
    launched.prints("TUI: the server asks for item/commandExecution/requestApproval");
    launched.prints("TUI: turn/completed");
    eventually("the session recorded what the server started", || {
        !shell.started_by_servers().is_empty()
    });
    let credential = LaunchCredential::read(&directory_of(&answer).join("credential"));
    Up {
        launched,
        answer,
        credential,
        created,
        shell,
    }
}

impl Up {
    fn directory(&self) -> PathBuf {
        directory_of(&self.answer)
    }

    /// The registration the launch published, as the program finds it.
    fn registration(&self) -> Vec<u8> {
        std::fs::read(&self.answer.environment[0].value).expect("the registration")
    }

    /// The launch record the backend keeps in its directory.
    fn record(&self) -> Vec<u8> {
        std::fs::read(self.directory().join("launch")).expect("the launch record")
    }
}

/// The arguments of the process that `recorded` names, as the process listing prints them. It is
/// asked for one process by its number, and never for every process, whose listing can print their
/// environments.
///
/// A number alone does not name a process, since the system gives it again once its process has
/// ended. So the process's start identity is read before the listing and again after it, and each
/// reading must equal `recorded`: what is printed is then of the process the case recorded, which
/// was running throughout. A process that has ended, or a number that another process holds, is a
/// failed read and never an empty answer or another process's arguments. A failure prints the
/// number and never the arguments.
fn arguments_of(recorded: &ProcessStartIdentity) -> String {
    read_arguments(recorded).unwrap_or_else(|why| panic!("{why}"))
}

/// The read that `arguments_of` makes, with its failure given back and not raised: the start
/// identity from the kernel's record of the process, and the listing of `ps` for its number.
fn read_arguments(recorded: &ProcessStartIdentity) -> Result<String, String> {
    let pid = recorded.pid.get();
    arguments_between(
        recorded,
        || {
            let number = u32::try_from(pid).map_err(|error| error.to_string())?;
            kr_ipc::identity::process_start_identity(number).map_err(|error| error.to_string())
        },
        || {
            let listed = std::process::Command::new("ps")
                .args(["-ww", "-o", "command=", "-p", &pid.to_string()])
                .output()
                .expect("the process listing runs");
            String::from_utf8_lossy(&listed.stdout).into_owned()
        },
    )
}

/// The sequence of a read of one process's arguments: its start identity (`start`), the listing,
/// its start identity again, and the comparison of both readings with `recorded`. The listing is
/// not run for a process that cannot be read, and what the listing printed is given back only when
/// both readings are the recorded one. The reason of a failure names the number and never the
/// arguments.
fn arguments_between(
    recorded: &ProcessStartIdentity,
    start: impl Fn() -> Result<ProcessStartIdentity, String>,
    listing: impl Fn() -> String,
) -> Result<String, String> {
    let pid = recorded.pid.get();
    let before = start().map_err(|why| {
        format!("process {pid} was running before its arguments were read: {why}")
    })?;
    let listed = listing();
    let after = start()
        .map_err(|why| format!("process {pid} was running after its arguments were read: {why}"))?;
    same_process(recorded, &before, &after)?;
    Ok(listed)
}

/// Whether both readings of a process's start identity, the one before a read of its arguments and
/// the one after it, are `recorded`. Each is compared, so that a number that another process holds
/// at either end of the read is a failure.
fn same_process(
    recorded: &ProcessStartIdentity,
    before: &ProcessStartIdentity,
    after: &ProcessStartIdentity,
) -> Result<(), String> {
    let pid = recorded.pid.get();
    for (when, reading) in [("before", before), ("after", after)] {
        if reading != recorded {
            return Err(format!(
                "the process with the number {pid} {when} its arguments were read is not the process whose start the case recorded"
            ));
        }
    }
    Ok(())
}

/// The failure of a registration and a launch record that name two endpoints, or `None` where both
/// name one. The message prints each endpoint through `shown`, since what each holds is what the
/// product wrote.
fn endpoints_differ(
    credential: &LaunchCredential,
    registered: &str,
    endpoint: &str,
) -> Option<String> {
    (registered != endpoint).then(|| {
        format!(
            "the registration and the launch record name one endpoint, and name {} and {}",
            shown(credential, registered),
            shown(credential, endpoint)
        )
    })
}

/// KR-REQ-12.14: no address the listener publishes has a network form, and its socket and the
/// folder it is in are private. This is the part of the evidence that the listener is never
/// exposed through iroh that the published addresses and the file modes show; the rest is argued
/// below.
///
/// What this shows, of a launch that a backend established the way a session does: the endpoint
/// the launch record and the registration name, and the gateway socket the launch record names for
/// the terminal, are each an absolute path of a socket file directly inside the launch's own
/// folder, which only its owner can enter (mode 0700), and the sockets are owner-only (mode 0600).
/// The registration and the launch record name one endpoint. The only URL among the three is the
/// terminal's, and its scheme is `unix` with no host, user, query or fragment. None of them has a
/// host name, a port or a relay address. The entry side is not shown here; two standing cases of
/// the worker's tests show part of it: `kr_req_12_14_the_transport_runs_over_an_endpoint_this_host_bound`
/// reads the peer of an accepted connection from the kernel (the transport in its name is the
/// bridge's link over the local endpoint, not the network transport), and
/// `kr_req_12_14_the_address_is_private_browsers_are_refused_and_nothing_printed_carries_a_credential`
/// refuses an address that something other than this machine could reach (an address, not a
/// connected peer).
///
/// What is argued and not shown: that no code joins the transport and the listener. The
/// transport hands a peer only typed control frames and data streams, and the listener's one
/// entry is the accept of its endpoint (`BoundEndpoint::accept`), which only a connection to the
/// socket file reaches. No case sends anything over the transport. The mode checks bind the
/// privacy of the socket and its folder, not the transport clause.
#[test]
fn kr_req_12_14_no_published_address_has_a_network_form_and_the_socket_and_folder_are_private() {
    let up = up();
    let directory = up.directory();
    let record: serde_json::Value = serde_json::from_slice(&up.record()).expect("a JSON record");
    // A registration that is not text fails in fixed words: the error of the conversion holds
    // every byte of what was read.
    let registration = String::from_utf8(up.registration())
        .unwrap_or_else(|_| panic!("the registration is text, and what was read is not"));
    let registered = registration
        .lines()
        .find_map(|line| line.strip_prefix("endpoint="))
        .expect("the registration names the endpoint");
    let endpoint = record["endpoint"]
        .as_str()
        .expect("the record names the endpoint");
    if let Some(why) = endpoints_differ(&up.credential, registered, endpoint) {
        panic!("{why}");
    }
    let gateway = record["gateway"]
        .as_str()
        .expect("the record names the gateway socket");
    assert!(
        gateway.starts_with("unix:///"),
        "the terminal's address is a URL of the unix scheme and has no host: {}",
        shown(&up.credential, gateway)
    );
    let gateway_path = gateway.strip_prefix("unix://").expect("the scheme");

    let mode = |path: &Path| {
        std::fs::metadata(path)
            .expect("it exists")
            .permissions()
            .mode()
            & 0o777
    };
    assert_eq!(
        mode(&directory),
        0o700,
        "the launch's folder is for its owner alone"
    );
    for (what, address) in [
        ("the endpoint", endpoint),
        ("the gateway socket", gateway_path),
    ] {
        let path = Path::new(address);
        assert!(
            path.is_absolute(),
            "{what} is an absolute path: {}",
            shown(&up.credential, address)
        );
        assert!(
            path.parent() == Some(directory.as_path()),
            "{what} is directly inside the launch's own folder: {}",
            shown(&up.credential, address)
        );
        assert!(
            std::fs::symlink_metadata(path)
                .expect("the address names a file")
                .file_type()
                .is_socket(),
            "{what} names a socket file"
        );
        assert_eq!(mode(path), 0o600, "{what} is owner-only");
        for network in ['@', '?', '#', ' '] {
            assert!(
                !address.contains(network),
                "{what} has no user, query, fragment or host part: {}",
                shown(&up.credential, address)
            );
        }
        assert!(
            !address.contains("://"),
            "{what} has no scheme of its own: {}",
            shown(&up.credential, address)
        );
    }
}

/// KR-REQ-12.14: no address, registration or record a launch publishes carries the launch's
/// credential, and no URL in them has a user, a host, a query or a fragment.
///
/// What is read, of a launch that is up: the registration as the program finds it, the launch
/// record the backend keeps, the answer the shell is given (variables and all), what the terminal
/// printed, and the name of every entry in the launch's folder. The credential is searched for in
/// each as the text the credential file holds and in five other forms of the same bytes. The
/// control for the search is each form planted in a text of its own. Every `://` in what is read
/// is checked for a shape: the scheme `unix`, an empty authority, and no `@`, `?` or `#`; the case
/// does not check that each URL is the terminal's own address.
#[test]
fn kr_req_12_14_no_registration_record_or_address_a_launch_publishes_carries_its_credential() {
    let up = up();
    for (form, planted) in up.credential.planted() {
        assert_eq!(
            up.credential.found_in(&planted),
            Some(form),
            "the search finds the {form} form of a credential"
        );
    }
    let directory = up.directory();
    let names: Vec<String> = std::fs::read_dir(&directory)
        .expect("the launch's folder")
        .map(|entry| {
            entry
                .expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    let texts: Vec<(&str, Vec<u8>)> = vec![
        ("the registration", up.registration()),
        ("the launch record", up.record()),
        (
            "the answer the shell is given",
            serde_json::to_vec(&up.answer).expect("the answer is JSON"),
        ),
        (
            "what the terminal printed",
            up.launched.printed().into_bytes(),
        ),
        (
            "the names in the launch's folder",
            names.join("\n").into_bytes(),
        ),
    ];
    let mut urls = 0_usize;
    for (what, text) in &texts {
        assert_eq!(
            up.credential.found_in(text),
            None,
            "{what} carries the credential"
        );
        let text = String::from_utf8_lossy(text);
        for token in text.split(|character: char| {
            character.is_whitespace() || matches!(character, '"' | '\'' | ',' | '<' | '>')
        }) {
            let Some((scheme, rest)) = token.split_once("://") else {
                continue;
            };
            urls += 1;
            let token = shown(&up.credential, token);
            assert!(
                scheme == "unix",
                "{what}: a URL with the scheme unix: {token}"
            );
            assert!(
                rest.starts_with('/'),
                "{what}: a URL with no host before its path: {token}"
            );
            assert!(
                !rest.contains(['@', '?', '#']),
                "{what}: a URL with no user, query or fragment: {token}"
            );
        }
    }
    assert!(urls >= 1, "the terminal's URL was among what was read");
}

/// The entries of the environment of the process that `recorded` names, as the kernel keeps them in
/// `/proc`, each entry whole (`NAME=value`, or a text with no `=`).
///
/// The process's directory is opened once. The start identity that the case recorded is checked
/// against the directory's own `stat`, and the environment is read through the same directory
/// handle, so what is read is the process whose identity was checked, whatever number the system
/// has given since. A process that has ended is a failed read and not an empty environment: its
/// directory no longer opens, or it answers no environment, or its start does not match. An
/// environment that is read and is empty is also refused, since a process the case started has at
/// least what the launch passed it. A failure prints the process's number and never an entry.
#[cfg(target_os = "linux")]
fn environment_of(recorded: &ProcessStartIdentity) -> Vec<Vec<u8>> {
    use rustix::fs::{CWD, Mode, OFlags, openat};
    use std::io::Read as _;

    let pid = recorded.pid.get();
    let directory = openat(
        CWD,
        format!("/proc/{pid}"),
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .unwrap_or_else(|error| panic!("the directory of process {pid} opens: {error}"));
    let read = |name: &str| -> std::io::Result<Vec<u8>> {
        let file = openat(
            &directory,
            name,
            OFlags::RDONLY | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        let mut bytes = Vec::new();
        std::fs::File::from(file).read_to_end(&mut bytes)?;
        Ok(bytes)
    };
    let stat = String::from_utf8_lossy(&read("stat").unwrap_or_else(|error| {
        panic!("the start of process {pid} is read through its directory: {error}")
    }))
    .into_owned();
    let started: Option<u64> = stat
        .rfind(')')
        .and_then(|close| stat.get(close + 1..))
        .and_then(|rest| rest.split_whitespace().nth(19))
        .and_then(|ticks| ticks.parse().ok());
    assert!(
        recorded.source == ProcessStartSource::LinuxProcStat
            && stat.split_whitespace().next() == Some(pid.to_string().as_str())
            && started == Some(recorded.start_value.get()),
        "the directory of process {pid} is the process whose start the case recorded"
    );
    let environment = read("environ")
        .unwrap_or_else(|error| panic!("the environment of process {pid} is read: {error}"));
    let entries: Vec<Vec<u8>> = environment
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
        .map(<[u8]>::to_vec)
        .collect();
    assert!(
        !entries.is_empty(),
        "the environment of process {pid} was read, and it ended or holds nothing"
    );
    entries
}

/// KR-REQ-12.14: the arguments of a process are given back only when the process's start identity,
/// read before the listing and again after it, is the one the case recorded both times, so that a
/// number which another process holds at either end of the read, or which no process holds, is a
/// failed read.
///
/// What is read: `arguments_between`, the sequence that `arguments_of` runs, with readings and a
/// listing that the case supplies, for a recorded identity and: two readings that equal it, whose
/// listing is given back and was run once; a first reading that is another start (the number is
/// held by another process); a second reading that is another start (the number was given again
/// during the listing); a first reading that fails (no process runs); and a second reading that
/// fails (the process ended during the listing). Each failure must name its own reason, and a
/// first reading that fails must run no listing. The case starts no process: the readings and the
/// listing are the case's own.
#[test]
fn kr_req_12_14_the_arguments_of_a_process_are_read_only_for_the_process_recorded() {
    use kr_protocol::identity::ProcessStartSource::LinuxProcStat;

    let recorded = ProcessStartIdentity::new(4242, LinuxProcStat, 1000);
    let reused = ProcessStartIdentity::new(4242, LinuxProcStat, 1001);
    let runs = std::cell::Cell::new(0_u32);
    let listing = || {
        runs.set(runs.get() + 1);
        "the program and its arguments".to_owned()
    };
    let ok = |identity: &ProcessStartIdentity| Ok(identity.clone());
    let none = || Err::<ProcessStartIdentity, String>("no such process".to_owned());
    // For each: what it is, the first and the second reading, the reason a failure must name (none
    // where the read must succeed), and how often the listing must have run.
    let cases = [
        (
            "two readings that are the recorded start",
            ok(&recorded),
            ok(&recorded),
            None,
            1,
        ),
        (
            "a first reading that is another start",
            ok(&reused),
            ok(&recorded),
            Some("before its arguments were read is not the process whose start the case recorded"),
            1,
        ),
        (
            "a second reading that is another start",
            ok(&recorded),
            ok(&reused),
            Some("after its arguments were read is not the process whose start the case recorded"),
            1,
        ),
        (
            "a first reading that fails",
            none(),
            ok(&recorded),
            Some("was running before its arguments were read"),
            0,
        ),
        (
            "a second reading that fails",
            ok(&recorded),
            none(),
            Some("was running after its arguments were read"),
            1,
        ),
    ];
    for (what, first, second, reason, listed) in cases {
        runs.set(0);
        let readings = std::cell::RefCell::new(vec![second, first]);
        let outcome = arguments_between(
            &recorded,
            || readings.borrow_mut().pop().expect("two readings at most"),
            listing,
        );
        match reason {
            None => assert!(
                outcome == Ok("the program and its arguments".to_owned()),
                "with {what} the arguments are given back"
            ),
            Some(reason) => assert!(
                outcome.as_ref().is_err_and(|why| why.contains(reason)),
                "with {what} the read fails, for the reason that it names"
            ),
        }
        assert_eq!(
            runs.get(),
            listed,
            "with {what} the listing runs as often as it may"
        );
    }
}

/// KR-REQ-12.14: the arguments of a running process are read through the kernel's record of its
/// start and the process listing, and are given back only for the start that was recorded.
///
/// What is read: `read_arguments`, which `arguments_of` calls, with its own readings and listing,
/// for this test program's own process: with the start identity the kernel gives for it, the
/// arguments are given back and hold the program's own name as it was started; with the same
/// number and a start one tick later, as if another process held the number, the read fails, for
/// the reason that the first reading is not the recorded start, the failure names the number, and
/// it holds none of the program's arguments. The case runs the listing once for each read, for its
/// own number, and starts nothing else.
#[test]
fn kr_req_12_14_the_arguments_of_a_running_process_are_read_for_its_recorded_start_only() {
    let own = kr_ipc::identity::process_start_identity(std::process::id())
        .expect("this program's start identity");
    let program = std::env::args().next().expect("this program's name");
    let read = read_arguments(&own).unwrap_or_default();
    assert!(
        read.contains(&program),
        "the control: the arguments read for this program's own start hold its name"
    );
    let later = ProcessStartIdentity::new(own.pid.get(), own.source, own.start_value.get() + 1);
    let Err(why) = read_arguments(&later) else {
        panic!("the arguments were read for a start one tick later than this program's own");
    };
    assert!(
        why.contains(&format!(
            "the process with the number {} before its arguments were read is not the process whose start the case recorded",
            own.pid.get()
        )),
        "the failure names the number and the reason that the first reading is not the recorded start"
    );
    assert!(
        !why.contains(&program),
        "the failure holds none of the arguments"
    );
}

/// The longest name of an environment entry that a failure prints.
const NAME_LIMIT: usize = 40;

/// How a failure names the entry at `index` of an environment that holds the credential: by the
/// index, and by its name only where the entry has one (the text before the first `=`), the name is
/// an identifier (a letter or an underscore, then letters, digits and underscores) of at most 40
/// bytes, and the name holds no run of 20 bytes of any form of the credential. An entry with no
/// name, or a name that is anything else, is named by its index alone, so that a credential that
/// stands where a name would stand, or is split at its own `=`, is never printed as one.
fn entry_label(credential: &LaunchCredential, index: usize, entry: &[u8]) -> String {
    let name = entry
        .iter()
        .position(|byte| *byte == b'=')
        .map(|at| &entry[..at]);
    match name {
        Some(name)
            if name.len() <= NAME_LIMIT
                && name
                    .first()
                    .is_some_and(|first| first.is_ascii_alphabetic() || *first == b'_')
                && name
                    .iter()
                    .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
                && !credential.holds_part(name, PART) =>
        {
            format!(
                "entry {index}, whose name is {}",
                String::from_utf8_lossy(name)
            )
        }
        _ => format!("entry {index}"),
    }
}

/// KR-REQ-12.14: a text that a failed control prints is printed whole only where it holds no form
/// of the credential and no run of 20 bytes of one, and otherwise as what it is.
///
/// What is read: `shown`, as the cases' messages use it, for each form of a credential planted in
/// a text that is text (the raw bytes of a credential are not text, so that form is not among
/// them), for 30 characters of the hexadecimal form planted in a text, and for a text that holds
/// nothing of the credential; and `shown_bytes`, which the Windows cases print bytes through, for
/// the raw-bytes form planted in bytes and for a text. A text that holds a form gives a message
/// that names the form and the text's length and holds no run of 20 bytes of the credential; a
/// text that holds a run of 20 bytes of one gives a message that says so, with the same two
/// properties; any other text is given back unchanged. The control is that a form is among those
/// planted. The case starts no process.
#[test]
fn kr_req_12_14_a_failed_control_prints_no_text_that_holds_the_credential() {
    const PLANTED: &str = "a9c29c465995faa0778d4f55a6d9d702571b7cee7ad18a4cec374e9ddca72dc4";
    let credential = LaunchCredential::from_hexadecimal(PLANTED);
    let mut forms = 0_usize;
    for (form, planted) in credential.planted() {
        let Ok(text) = String::from_utf8(planted) else {
            continue;
        };
        forms += 1;
        let message = shown(&credential, &text);
        assert!(
            message
                == format!(
                    "(not printed, {} bytes: it holds the credential in its {form} form)",
                    text.len()
                ),
            "the message for a text that holds the {form} form is not the one expected"
        );
        assert!(
            !credential.holds_part(message.as_bytes(), 20),
            "the message for a text that holds the {form} form holds a run of the credential"
        );
    }
    assert!(
        forms >= 5,
        "the control: the forms that are text were planted"
    );
    let part = format!("before {} after", &PLANTED[..30]);
    let message = shown(&credential, &part);
    assert!(
        message
            == format!(
                "(not printed, {} bytes: it holds a part of the credential)",
                part.len()
            ),
        "the message for a text that holds part of the credential is not the one expected"
    );
    assert!(
        !credential.holds_part(message.as_bytes(), 20),
        "the message for a text that holds part of the credential holds a run of it"
    );
    let clean = "unix:///a/folder/gw.sock --remote";
    assert!(
        shown(&credential, clean) == clean,
        "a text with nothing of the credential is printed whole"
    );
    let (_, raw) = credential
        .planted()
        .into_iter()
        .find(|(form, _)| *form == "raw bytes")
        .expect("the control: the raw-bytes form is planted");
    let message = shown_bytes(&credential, &raw);
    assert!(
        message
            == format!(
                "(not printed, {} bytes: it holds the credential in its raw bytes form)",
                raw.len()
            ),
        "the message for bytes that hold the raw-bytes form is not the one expected"
    );
    assert!(
        !credential.holds_part(message.as_bytes(), PART),
        "the message for bytes that hold the raw-bytes form holds a run of the credential"
    );
    assert!(
        shown_bytes(&credential, clean.as_bytes()) == clean,
        "bytes with nothing of the credential are printed whole"
    );
}

/// KR-REQ-12.14: the failure of a registration and a launch record that name two endpoints prints
/// each endpoint through `shown`, so that an endpoint that holds the credential is not printed.
///
/// What is read: `endpoints_differ`, as the case for the published addresses calls it, for each
/// form of a credential planted in a text that is text, in the registration's endpoint and then in
/// the record's, against an endpoint that holds nothing of the credential. The message must exist,
/// hold no run of 20 bytes of the credential, and, for a planted text, say that it was not
/// printed. The controls: one endpoint twice is no difference, and two endpoints with nothing of
/// the credential are both printed whole. The case starts no process, and its own failures print
/// no endpoint.
#[test]
fn kr_req_12_14_two_endpoints_that_differ_print_no_run_of_the_credential() {
    const PLANTED: &str = "a9c29c465995faa0778d4f55a6d9d702571b7cee7ad18a4cec374e9ddca72dc4";
    const CLEAN: &str = "/a/folder/endpoint.sock";
    let credential = LaunchCredential::from_hexadecimal(PLANTED);
    assert!(
        endpoints_differ(&credential, CLEAN, CLEAN).is_none(),
        "the control: one endpoint twice is no difference"
    );
    let other = "/another/folder/endpoint.sock";
    let message = endpoints_differ(&credential, CLEAN, other).unwrap_or_default();
    assert!(
        message.contains(CLEAN) && message.contains(other),
        "the control: two endpoints with nothing of the credential are both printed"
    );
    let mut forms = 0_usize;
    for (form, planted) in credential.planted() {
        let Ok(text) = String::from_utf8(planted) else {
            continue;
        };
        forms += 1;
        for (place, registered, endpoint) in [
            ("the registration's", text.as_str(), CLEAN),
            ("the record's", CLEAN, text.as_str()),
        ] {
            let message = endpoints_differ(&credential, registered, endpoint).unwrap_or_default();
            assert!(
                message.contains("(not printed"),
                "the message for the {form} form in {place} endpoint says it was not printed"
            );
            assert!(
                !credential.holds_part(message.as_bytes(), PART),
                "the message for the {form} form in {place} endpoint holds a run of the credential"
            );
        }
    }
    assert!(
        forms >= 5,
        "the control: the forms that are text were planted"
    );
}

/// KR-REQ-12.14: a failure that names an environment entry holding the credential names it by its
/// index, and by its name only where the name is an identifier of at most 40 bytes that holds no
/// run of 20 bytes of the credential, so that the message never holds a run of 20 bytes of it.
///
/// What is read: the message `entry_label` gives, as the environment cases print it, for entries
/// planted in the form an environment holds them (`NAME=value`, or a text with no `=`): a named
/// entry that holds each form of a credential, each form alone with no name (the padded base64 form
/// ends in `=`, which would split 43 of its 44 characters off as a name), each form's first 40
/// bytes as a name, an entry whose name is 60 bytes long, and names that are no identifier. The
/// control for the check is that a 20-byte part of a form is found as a part and unrelated text
/// is not. The case starts no process, and its own failures print no credential, whole or in
/// part.
#[test]
fn kr_req_12_14_the_message_for_an_environment_entry_never_prints_the_credential() {
    const PLANTED: &str = "a9c29c465995faa0778d4f55a6d9d702571b7cee7ad18a4cec374e9ddca72dc4";
    const INDEX: usize = 7;
    let credential = LaunchCredential::from_hexadecimal(PLANTED);
    for (form, written) in credential.forms() {
        assert!(
            credential.holds_part(&written[written.len() - 20..], 20),
            "the control: a part of the {form} form is found as a part"
        );
    }
    assert!(
        !credential.holds_part(
            b"STAND_IN_COMMAND=[\"/bin/sh\", \"-c\", \"sleep 120 & wait\"]",
            20
        ),
        "the control: unrelated text holds no part of a credential"
    );

    // What each planted entry is, the entry, and the name its message may hold.
    let mut planted: Vec<(String, Vec<u8>, Option<&str>)> = Vec::new();
    for (form, written) in credential.forms() {
        let mut named = b"NOTE=".to_vec();
        named.extend_from_slice(written);
        planted.push((format!("the {form} form after a name"), named, Some("NOTE")));
        planted.push((format!("the {form} form alone"), written.to_vec(), None));
        let mut cut = written[..written.len().min(40)].to_vec();
        cut.extend_from_slice(b"=value");
        planted.push((
            format!("the first 40 bytes of the {form} form as a name"),
            cut,
            None,
        ));
        let mut whole = written.to_vec();
        whole.extend_from_slice(b"=value");
        planted.push((format!("the {form} form as a name"), whole, None));
    }
    let mut long = vec![b'N'; 60];
    long.extend_from_slice(b"=value");
    planted.push(("a name of 60 bytes".to_owned(), long, None));
    for (what, entry) in [
        ("a name with a space", &b"NOT A NAME=value"[..]),
        ("a name that starts with a digit", b"1NAME=value"),
        ("an entry with no name", b"= a value"),
    ] {
        planted.push((what.to_owned(), entry.to_vec(), None));
    }
    for (what, entry, name) in planted {
        let message = entry_label(&credential, INDEX, &entry);
        let expected = name.map_or_else(
            || format!("entry {INDEX}"),
            |name| format!("entry {INDEX}, whose name is {name}"),
        );
        assert!(
            message == expected,
            "the message for {what} is not the one expected, which holds the index and a name only where one may be printed"
        );
        assert!(
            !credential.holds_part(message.as_bytes(), 20),
            "the message for {what} holds 20 or more consecutive characters of the credential"
        );
    }
}

/// KR-REQ-12.14: the credential is in no argument of the terminal, the server or what the server
/// started, as they stand at one moment, in no variable of the terminal's or the server's
/// environment on Linux, and in no word of the record of what the worker's places of creation
/// made.
///
/// What is read, of a launch that is up: the arguments of the terminal, which the launcher
/// became; of the one server the backend started for it; and of each process the session records
/// below the server, each from the process listing, asked for that one process by its number, and
/// between two readings of the process's start identity that must both equal the one the case
/// recorded for it (the session's record for the server and for each command it started, the
/// case's own reading for the terminal), so that a process that has ended, or a number that
/// another process holds, is a failed read. On Linux, the environment of the terminal and of the
/// server, each entry whole (names and entries with no `=` too), read through one handle on the
/// process's directory in `/proc`, opened once and checked against the same recorded identity; a
/// process that has ended is a failed read, and a failed assertion prints a variable's name only
/// where it is a short identifier that holds no run of 20 bytes of the credential, and never a
/// value. A failed control prints the arguments it read only where they hold no run of 20 bytes
/// of the credential. And the record of creations that the worker's places of creation write
/// before they make a process: in this launch it holds the server's start, the one creation the
/// case begins the record before, and no probe, question or check, which this launch does not
/// run. The credential is searched for in its six forms in every read; in the arguments and the
/// words of the creation record, which are text, the raw-bytes form is searched for but cannot be
/// found in text. The control for the
/// reading is the terminal's own arguments, which hold the terminal's address as the product
/// passes it, where a credential in a URL would be, the server's, which hold the server's own
/// mode, the terminal's environment, which holds the variable the shell exported, the server's
/// environment, which holds the variable its start passes (the command it runs), and the creation
/// record, which holds the server's start. The control for the search is each form planted in a
/// text of its own.
///
/// Not read: the launcher's arguments before it became the terminal (the shell's answer sets
/// them, and the case for the addresses reads that answer), a process the terminal starts (the
/// stand-in starts none), a process that ended without a record of its creation, an environment
/// where there is no `/proc`, and a file name outside the launch's folder.
#[test]
fn kr_req_12_14_the_credential_is_in_no_argument_of_the_terminal_the_server_or_what_it_started() {
    let up = up();
    for (form, planted) in up.credential.planted() {
        assert_eq!(
            up.credential.found_in(&planted),
            Some(form),
            "the search finds the {form} form of a credential"
        );
    }
    // The terminal's start, recorded while the case holds the child, which it does not collect
    // before the launch is dropped.
    let terminal_identity = kr_ipc::identity::process_start_identity(up.launched.child.id())
        .expect("the terminal's start identity");
    let terminal = arguments_of(&terminal_identity);
    let gateway = format!("unix://{}", up.directory().join("gw.sock").display());
    assert!(
        terminal.contains("--remote") && terminal.contains(&gateway),
        "the reading is of the terminal, which is given the gateway's address: {:?}",
        shown(&up.credential, &terminal)
    );
    let servers = up.shell.servers();
    assert_eq!(servers.len(), 1, "{servers:?}");
    let server = arguments_of(&servers[0]);
    assert!(
        server.contains("app-server"),
        "the reading is of the server: {:?}",
        shown(&up.credential, &server)
    );
    let mut read = vec![("the terminal", terminal), ("the server", server)];
    let started = up.shell.started_by_servers();
    assert!(!started.is_empty(), "the server started a command");
    for process in &started {
        let arguments = arguments_of(process);
        assert!(
            !arguments.trim().is_empty(),
            "the command {process:?} is running and has arguments"
        );
        read.push(("a command the server started", arguments));
    }
    for (what, arguments) in read {
        assert_eq!(
            up.credential.found_in(arguments.as_bytes()),
            None,
            "the arguments of {what} carry the credential"
        );
    }

    #[cfg(target_os = "linux")]
    {
        let exported = &up.answer.environment[0];
        // What each environment must hold for the read to count: the variable the shell exported
        // for the terminal, and the variable the server's start passes for the server, which it
        // takes the command it runs from.
        let passed = format!("STAND_IN_COMMAND={COMMAND}");
        for (what, identity, control) in [
            (
                "the terminal",
                &terminal_identity,
                format!("{}={}", exported.name, exported.value),
            ),
            ("the server", &servers[0], passed),
        ] {
            let environment = environment_of(identity);
            assert!(
                environment
                    .iter()
                    .any(|entry| entry.as_slice() == control.as_bytes()),
                "the control: the environment of {what} holds the variable it was given at its start"
            );
            for (index, entry) in environment.iter().enumerate() {
                assert!(
                    up.credential.found_in(entry).is_none(),
                    "{} of the environment of {what} holds the credential",
                    entry_label(&up.credential, index, entry)
                );
            }
        }
    }

    // The error of a read of the record holds the line it could not read.
    let created = kr_ipc::testing::created::read(&up.created).unwrap_or_else(|why| {
        panic!(
            "the creation record is read: {}",
            shown(&up.credential, &why)
        )
    });
    assert!(
        created.iter().any(|line| line.what == "backend"),
        "the control: the creation record holds the server's start: {:?}",
        created
            .iter()
            .map(|line| shown(&up.credential, &line.what))
            .collect::<Vec<_>>()
    );
    for line in &created {
        for (position, word) in std::iter::once(&line.program)
            .chain(&line.arguments)
            .enumerate()
        {
            assert!(
                up.credential.found_in(word.as_bytes()).is_none(),
                "word {position} of a creation of {:?} carries the credential",
                shown(&up.credential, &line.what)
            );
        }
    }
}

/// What a paired device pulls of one instance while it is up, as the worker's methods answer it:
/// the answers of `agent.snapshot`, `agent.capabilities`, `agent.commands`, `agent.terminal_commands`,
/// `agent.approval.inspect` (for each pending resource, and for one the broker does not hold, whose
/// refusal is the answer) and `agent.instances`. The first five are made with the broker's own
/// function that serves the method; `agent.instances` is the whole result the worker's service
/// returns to a local client over its own endpoint, the page of agent resources included. Each
/// answer is serialised as JSON (a refusal as its debug text). What the service adds around an
/// answer, its frame, is not read.
///
/// The session's package decodes approvals, so the inspection of a pending resource answers with
/// its record, and that record is searched. What is refused in this launch is the inspection of a
/// resource the broker does not hold, and the case asserts that refusal.
fn pulled(shell: &Gateway, instance: ApplicationInstanceId) -> client_state::Read {
    let mut pulled = client_state::pulled_from_the_broker(&shell.broker, instance, true);
    let result = agent_instances(shell);
    assert!(
        result
            .agent_instances
            .instances
            .iter()
            .any(|listed| listed.application_instance_id == instance),
        "the control: the list of instances holds the running one"
    );
    assert!(
        shell.broker.resource_snapshot().resources.is_empty()
            || !result.agent_resources.resources.is_empty(),
        "the control: the page of resources holds what the broker holds"
    );
    pulled.push((
        "the answer to agent.instances",
        serde_json::to_vec(&result).expect("the result is JSON"),
    ));
    pulled
}

/// The result of `agent.instances` as the worker's service answers a local client of the session:
/// the call goes over the service's own endpoint, so the page of agent resources the service
/// cuts and the list of instances are both in what is returned.
fn agent_instances(shell: &Gateway) -> kr_protocol::recovery::AgentInstancesResult {
    use kr_ipc::client::LocalClient;
    use kr_protocol::hello::ReceiveLimits;
    use kr_protocol::ids::BuildId;
    use kr_protocol::local::LocalClientKind;
    use kr_protocol::method::Method;
    use kr_protocol::recovery::{AgentInstancesParams, AgentInstancesResult};
    use kr_protocol::scalars::Nullable;
    use kr_protocol::session::DisplayNumber;

    let service = shell
        .service
        .as_ref()
        .expect("the session is served by a worker service");
    let endpoint = shell
        .placed
        .host
        .environment()
        .worker_endpoint(DisplayNumber::new(1))
        .expect("the service's endpoint");
    shell.runtime.block_on(async {
        let listener = kr_ipc::endpoint::Listener::bind(&endpoint).expect("the endpoint binds");
        tokio::spawn(std::sync::Arc::clone(service).serve(listener));
        let mut client = tokio::time::timeout(
            LIVENESS,
            LocalClient::connect_receiving(
                &endpoint,
                LocalClientKind::Cli,
                BuildId::new("kr-hook-test/0").expect("a build identifier"),
                ReceiveLimits::default(),
            ),
        )
        .await
        .expect("the service answers a local client in time")
        .expect("a local client connects");
        let answer = tokio::time::timeout(
            LIVENESS,
            client.request(
                Method::AgentInstances,
                &AgentInstancesParams {
                    session_id: session(),
                    agent_resources_from: Nullable::null(),
                },
            ),
        )
        .await
        .expect("the service answers agent.instances in time")
        .expect("the call reaches the service")
        .expect("the service serves agent.instances");
        answer
            .to_typed::<AgentInstancesResult>()
            .expect("the result decodes")
    })
}

/// KR-REQ-12.14: the credential is in no record a client is told of a launch, and in no answer a
/// paired device pulls of it.
///
/// What is read: every delivery the session's view is sent from the launch's start to the end of
/// its instance, which is what the session tells an attached view (the instance announcements as
/// the JSON they travel as, the resource events, any other delivery as its debug text, and the
/// output the session streams, which this launch's terminal does not write: its output is read by
/// the case for the addresses, from the file the harness keeps); the answers a paired device pulls
/// while the launch is up (`pulled`: `agent.instances` as the service returns it whole, the other
/// four as the broker's functions answer them); and the launch profile the broker holds for the
/// instance (as JSON), the instance's binding, the live bindings, the pending resources and the
/// resource snapshot. The credential is searched for in its six forms, in three scans in this
/// order: what the broker holds, what is pulled, and what the view is told. The control for the
/// search is each form planted in a text of its own, and the control for the reading is that the
/// view was told the instance began and ended, the pending approval's inspection answers with its
/// record while the inspection of a resource the broker does not hold is refused, and the profile
/// names the arguments the program ran, which hold the terminal's address.
///
/// In this launch the session's package decodes approvals and the session is served by a worker
/// service. The instance's start summary stays in the session's live list, so a credential in it
/// is found by the scan of what is pulled; the end summary leaves that list, so a credential in it
/// is found only by the scan of what the view is told.
///
/// Not read, and no argument is made here that they are clean: these answers that the worker's
/// service gives a client. `events.snapshot` answers with the session's snapshot and
/// a page of agent resources; the resources are read here as the broker holds them and as
/// `agent.instances` returns them, and the snapshot's own frame and cursors are not read.
/// `events.subscribe` delivers the session's events to a client's connection from a cursor; the
/// case reads what the session sends its view, which is not a client's subscription.
/// `session.read` and `history.page` answer with the session's metadata and state and its
/// retained history, which this case does not read. Other reads of the service, such as lists,
/// descriptions, the processes read, previews, images, times and host information, are not read
/// either; the case names some of them and makes no claim about the rest. Also not read: the
/// frames the service writes around the answers that are read, what the controller sends over
/// the transport, the controller's attention and push items, and a
/// Windows launch, where no gateway runs: the case
/// `kr_req_12_14_the_credential_is_in_no_record_a_client_is_told_of_a_windows_launch` in
/// `launch_windows.rs` reads that launch.
#[test]
fn kr_req_12_14_the_credential_is_in_no_record_a_client_is_told_of_a_launch() {
    // A session served by a worker service, whose package decodes approvals: the inspection of a
    // pending approval answers, and `agent.instances` can be pulled whole.
    let mut up = up_in(Gateway::shaped(
        true,
        "",
        Ledger::Service,
        &kr_worker::broker::connectors::fixture::Shape::codex_backend_answering(),
    ));
    for (form, planted) in up.credential.planted() {
        assert_eq!(
            up.credential.found_in(&planted),
            Some(form),
            "the search finds the {form} form of a credential"
        );
    }
    let (mut told, began) = client_state::told_until(&up.shell.runtime, &up.shell.view, |_| true);
    let instance = began[0].instance.application_instance_id;
    assert!(
        !began[0].instance.ended_at.is_present(),
        "the first announcement is of the instance running: {}",
        shown(&up.credential, &format!("{:?}", began[0]))
    );
    let profile = up
        .shell
        .broker
        .profile_of(instance)
        .expect("the launch's profile is recorded");
    let gateway = format!("unix://{}", up.directory().join("gw.sock").display());
    assert!(
        profile.arguments.contains(&gateway),
        "the profile holds the arguments the program ran: {}",
        shown(&up.credential, &format!("{:?}", profile.arguments))
    );
    let held: Vec<(&str, Vec<u8>)> = vec![
        (
            "the launch profile",
            serde_json::to_vec(&profile).expect("a profile is JSON"),
        ),
        (
            "the instance's binding",
            format!("{:?}", up.shell.broker.binding_state(instance)).into_bytes(),
        ),
        (
            "the live bindings",
            format!("{:?}", up.shell.broker.live_bindings()).into_bytes(),
        ),
        (
            "the pending resources",
            format!("{:?}", up.shell.broker.pending_resources()).into_bytes(),
        ),
        (
            "the resource snapshot",
            format!("{:?}", up.shell.broker.resource_snapshot()).into_bytes(),
        ),
    ];
    let pulled = pulled(&up.shell, instance);

    let _ = up.launched.child.kill();
    let _ = up.launched.ends();
    let (rest, ended) = client_state::told_until(&up.shell.runtime, &up.shell.view, |event| {
        event.instance.ended_at.is_present()
    });
    told.extend(rest);
    assert!(
        ended
            .last()
            .is_some_and(|event| event.instance.ended_at.is_present()),
        "the view was told the instance ended"
    );
    // Three scans, in this order, so that the line that fails names what carried the credential:
    // what the broker holds, what a paired device pulls while the instance is up, and what the
    // view is told from the start to the end.
    for (what, bytes) in held {
        assert_eq!(
            up.credential.found_in(&bytes),
            None,
            "{what} carries the credential"
        );
    }
    for (what, bytes) in pulled {
        assert_eq!(
            up.credential.found_in(&bytes),
            None,
            "{what}, which a paired device pulls, carries the credential"
        );
    }
    for (what, bytes) in told {
        assert_eq!(
            up.credential.found_in(&bytes),
            None,
            "{what}, which the view is told, carries the credential"
        );
    }
}
