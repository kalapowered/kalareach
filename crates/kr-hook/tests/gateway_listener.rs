//! What a launch publishes of the worker's local listener, against a real launch.
//!
//! Each case starts a backend through the worker's own command backends, as a session does, and
//! launches the Codex stand-in as the terminal, which runs through the gateway with a server of its
//! own. It then reads what the product printed, handed out, passed as arguments or told a client of
//! that launch, and looks for the launch's credential in it. The stand-in is built by the workspace
//! (`cargo build -p kr-codex-stand-in` for a package-scoped run). The cases read the arguments of
//! the processes the launch started and end them at the end, so they run inside the process
//! namespace the suite's runner gives, not directly on a developer's machine.

#![cfg(unix)]

mod common;

use std::os::unix::fs::{FileTypeExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};

use common::LIVENESS;
use common::credential::LaunchCredential;
use common::gateway::{COMMAND, Gateway, Launched, directory_of, eventually};
use kr_protocol::root::CommandBackend;

/// A launch that is up: the terminal has run its turn through the gateway and stays connected, and
/// the server's command is running.
struct Up {
    launched: Launched,
    answer: CommandBackend,
    credential: LaunchCredential,
    // Declared last: the shell's backends end what is left once the launch has let go.
    shell: Gateway,
}

fn up() -> Up {
    let shell = Gateway::new();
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

/// The arguments of one process, as the process listing prints them. It is asked for one process
/// by its number, and never for every process, whose listing can print their environments.
fn arguments_of(pid: u64) -> String {
    let listed = std::process::Command::new("ps")
        .args(["-ww", "-o", "command=", "-p", &pid.to_string()])
        .output()
        .expect("the process listing runs");
    String::from_utf8_lossy(&listed.stdout).into_owned()
}

/// KR-REQ-12.14: no address the listener publishes has a network form, and its socket and the
/// folder it is in are private. With two standing cases for the entry side, this is the evidence
/// that the listener is never exposed through iroh.
///
/// What this shows, of a launch that a backend established the way a session does: the endpoint
/// the launch record and the registration name, and the gateway socket the launch record names for
/// the terminal, are each an absolute path of a socket file directly inside the launch's own
/// folder, which only its owner can enter (mode 0700), and the sockets are owner-only (mode 0600).
/// The registration and the launch record name one endpoint. The only URL among the three is the
/// terminal's, and its scheme is `unix` with no host, user, query or fragment. None of them has a
/// host name, a port or a relay address. The entry side is not shown here; two standing cases of
/// the worker's tests show it: `kr_req_12_14_the_transport_runs_over_an_endpoint_this_host_bound`
/// reads the peer of an accepted connection from the kernel, and
/// `kr_req_12_14_the_address_is_private_browsers_are_refused_and_nothing_printed_carries_a_credential`
/// refuses an address that something other than this machine could reach.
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
    let registration = String::from_utf8(up.registration()).expect("a text registration");
    let registered = registration
        .lines()
        .find_map(|line| line.strip_prefix("endpoint="))
        .expect("the registration names the endpoint");
    let endpoint = record["endpoint"]
        .as_str()
        .expect("the record names the endpoint");
    assert_eq!(
        registered, endpoint,
        "the registration and the launch record name one endpoint"
    );
    let gateway = record["gateway"]
        .as_str()
        .expect("the record names the gateway socket");
    assert!(
        gateway.starts_with("unix:///"),
        "the terminal's address is a URL of the unix scheme and has no host: {gateway}"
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
        assert!(path.is_absolute(), "{what} is an absolute path: {address}");
        assert_eq!(
            path.parent(),
            Some(directory.as_path()),
            "{what} is directly inside the launch's own folder"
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
                "{what} has no user, query, fragment or host part: {address}"
            );
        }
        assert!(
            !address.contains("://"),
            "{what} has no scheme of its own: {address}"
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
/// control for the search is each form planted in a text of its own. The launch's credential file
/// is read too, and is found to hold it, so the search reads where the credential is. Every `://`
/// in what is read is a URL, and each is the terminal's `unix` address: an empty authority, and no
/// `@`, `?` or `#`.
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
    let credential_file = std::fs::read(directory.join("credential")).expect("the credential file");
    assert_eq!(
        up.credential.found_in(&credential_file),
        Some("hexadecimal"),
        "the control: the credential is in the one file that holds it"
    );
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
            assert_eq!(scheme, "unix", "{what}: {token}");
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

/// KR-REQ-12.14: the credential is in no argument of a process a launch starts.
///
/// The processes are the terminal, which the launcher became; the server the backend started for
/// it; and what the server started. Each one's arguments are read from the process listing, asked
/// for that one process by its number, and the credential is searched for in all its forms. The
/// control for the reading is the terminal's own arguments, which hold the terminal's address as
/// the product passes it, where a credential in a URL would be, and the server's, which hold the
/// server's own mode. The control for the search is each form planted in a text of its own.
#[test]
fn kr_req_12_14_the_credential_is_in_no_argument_of_a_process_the_launch_started() {
    let up = up();
    for (form, planted) in up.credential.planted() {
        assert_eq!(
            up.credential.found_in(&planted),
            Some(form),
            "the search finds the {form} form of a credential"
        );
    }
    let terminal = arguments_of(u64::from(up.launched.child.id()));
    let gateway = format!("unix://{}", up.directory().join("gw.sock").display());
    assert!(
        terminal.contains("--remote") && terminal.contains(&gateway),
        "the reading is of the terminal, which is given the gateway's address: {terminal:?}"
    );
    let servers = up.shell.servers();
    assert_eq!(servers.len(), 1, "{servers:?}");
    let server = arguments_of(servers[0].pid.get());
    assert!(
        server.contains("app-server"),
        "the reading is of the server: {server:?}"
    );
    let mut read = vec![("the terminal", terminal), ("the server", server)];
    let started = up.shell.started_by_servers();
    assert!(!started.is_empty(), "the server started a command");
    for process in &started {
        let arguments = arguments_of(process.pid.get());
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
            "the arguments of {what} carry the credential: {arguments:?}"
        );
    }
}

/// Everything the session's view is sent until `stop` says that an announcement is the last one
/// wanted, serialised, and the announcements themselves. An announcement is serialised as the JSON
/// it travels as, output as its bytes, and anything else as its debug text.
fn told_until(
    shell: &Gateway,
    stop: impl Fn(&kr_protocol::projection::AgentInstanceEvent) -> bool,
) -> (
    Vec<(&'static str, Vec<u8>)>,
    Vec<kr_protocol::projection::AgentInstanceEvent>,
) {
    use kr_worker::output::OutputDelivery;

    let mut stream = shell.view.stream.lock().expect("the view's stream");
    let mut told = Vec::new();
    let mut announced = Vec::new();
    shell.runtime.block_on(async {
        loop {
            let Ok(Some(delivery)) = tokio::time::timeout(LIVENESS, stream.recv()).await else {
                panic!("the view was not told what the case waits for");
            };
            stream.written(delivery.len());
            match delivery {
                OutputDelivery::AgentInstance { event, .. } => {
                    told.push((
                        "an instance announcement",
                        serde_json::to_vec(&*event).expect("an announcement is JSON"),
                    ));
                    let last = stop(&event);
                    announced.push(*event);
                    if last {
                        return;
                    }
                }
                OutputDelivery::Bytes { bytes, .. } | OutputDelivery::Screen { bytes, .. } => {
                    told.push(("terminal output", bytes.to_vec()));
                }
                other => told.push(("another delivery", format!("{other:?}").into_bytes())),
            }
        }
    });
    (told, announced)
}

/// KR-REQ-12.14: the credential is in no record a client is told of a launch.
///
/// What is read, from the launch's start to the end of its instance: every delivery the session's
/// view is sent, which is what the worker tells an attached client (the instance announcements as
/// the JSON they travel as, the resource events, any terminal output); and, while the launch is
/// up, the launch profile the broker holds for the instance (as JSON), the instance's binding, the
/// live bindings, the pending resources and the resource snapshot. The credential is searched for
/// in all its forms. The control for the search is each form planted in a text of its own, and the
/// control for the reading is that the view was told the instance began and ended and the profile
/// names the arguments the program ran, which hold the terminal's address.
#[test]
fn kr_req_12_14_the_credential_is_in_no_record_a_client_is_told_of_a_launch() {
    let mut up = up();
    for (form, planted) in up.credential.planted() {
        assert_eq!(
            up.credential.found_in(&planted),
            Some(form),
            "the search finds the {form} form of a credential"
        );
    }
    let (mut told, began) = told_until(&up.shell, |_| true);
    let instance = began[0].instance.application_instance_id;
    assert!(
        !began[0].instance.ended_at.is_present(),
        "the first announcement is of the instance running: {:?}",
        began[0]
    );
    let profile = up
        .shell
        .broker
        .profile_of(instance)
        .expect("the launch's profile is recorded");
    let gateway = format!("unix://{}", up.directory().join("gw.sock").display());
    assert!(
        profile.arguments.contains(&gateway),
        "the profile holds the arguments the program ran: {:?}",
        profile.arguments
    );
    let mut held: Vec<(&str, Vec<u8>)> = vec![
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

    let _ = up.launched.child.kill();
    let _ = up.launched.ends();
    let (rest, ended) = told_until(&up.shell, |event| event.instance.ended_at.is_present());
    told.extend(rest);
    assert!(
        ended
            .last()
            .is_some_and(|event| event.instance.ended_at.is_present()),
        "the view was told the instance ended"
    );
    held.extend(told.iter().map(|(what, bytes)| (*what, bytes.clone())));
    for (what, bytes) in held {
        assert_eq!(
            up.credential.found_in(&bytes),
            None,
            "{what} carries the credential"
        );
    }
}
