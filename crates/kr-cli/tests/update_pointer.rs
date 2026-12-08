//! `kr host update` with no archive and no update channel: the host reads the pointer that a tester
//! release publishes, downloads the archive it names, and hands that archive to the update's own
//! steps, which check the signed manifest.
//!
//! The host is assembled as the update suite assembles it: a store with one release current, whose
//! own `kr` runs. The pointer and the archives come from a server on a loopback address of the
//! case's own, which records every request. The address the programs read, and the base the archive
//! addresses are made under, are named in two variables that a debug build reads and a release build
//! does not; each case checks first that both name its own server.
//!
//! The pointer is a hint outside any signature: these cases show that it can hide an update and
//! cannot make a host take code the release keys did not sign, or go back to an older release.

// The host and the releases come from the update suite's harness, which this file uses a part of.
#![allow(dead_code, unused_imports)]
#![cfg(not(windows))]

mod stored_formats;
mod support;
#[path = "../../kr-controller/tests/teardown/mod.rs"]
mod teardown;

include!("support/update_harness.rs");

use std::io::Read as _;
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// The most the server holds a request open for, in case a program never reads or ends.
const BOUND: Duration = Duration::from_secs(30);

/// What the server does with one path.
#[derive(Clone)]
enum Route {
    /// Sends this body whole.
    Body(Vec<u8>),
    /// Sends this body and then `extra` zero bytes, with no length declared, as a server does that
    /// keeps going.
    BodyAndMore(Vec<u8>, u64),
    /// Answers with a redirect to this address.
    Redirect(String),
    /// Sends this body whole, after noting whether this path still exists: a folder that an
    /// earlier run left, which the run is to have removed before it asks for the archive.
    BodyChecking(Vec<u8>, std::path::PathBuf),
    /// Sends the first half of this body under a length that declares all of it, and then says
    /// nothing until the program closes the connection, or for `STALL` at most.
    Stalled(Vec<u8>),
}

/// The most that a `Stalled` route holds a connection open with nothing to say. When it lets go
/// the program sees a body that is too short, which is another refusal than the silence's.
const STALL: Duration = Duration::from_secs(20);

/// A server on loopback for the pointer and the archives, that records what it was asked for.
struct PointerServer {
    port: u16,
    asked: Arc<Mutex<Vec<String>>>,
    routes: Arc<Mutex<Vec<(String, Route)>>>,
    sent: Arc<AtomicU64>,
    /// Whether a path that a `BodyChecking` route watches still existed when it was asked for.
    left_standing: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    /// The accepting thread, which gives the threads of the connections when it ends.
    serving: Option<std::thread::JoinHandle<Vec<std::thread::JoinHandle<()>>>>,
}

/// How long the end of the server waits for each thread of a connection, at most. A connection
/// ends when the program that made it closes it, or at its own read, write or sending bound.
const CONNECTION_END: Duration = Duration::from_secs(15);

/// Waits for `thread` to end for `bound` at most; a thread that has not ended by then is left to
/// end by itself.
fn join_within(thread: std::thread::JoinHandle<()>, bound: Duration) {
    let began = Instant::now();
    while !thread.is_finished() {
        if began.elapsed() >= bound {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let _ = thread.join();
}

impl PointerServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback listener");
        let port = listener.local_addr().expect("an address").port();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let routes = Arc::new(Mutex::new(Vec::new()));
        let sent = Arc::new(AtomicU64::new(0));
        let left_standing = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let (seen, known, counted, stopped) = (
            Arc::clone(&asked),
            Arc::clone(&routes),
            Arc::clone(&sent),
            Arc::clone(&stop),
        );
        let noted = Arc::clone(&left_standing);
        listener
            .set_nonblocking(true)
            .expect("a listener that does not wait");
        let serving = std::thread::spawn(move || {
            // Looks for a connection and for the flag every few milliseconds, for two minutes at
            // most, so that no wait of this server outlasts its case.
            let began = Instant::now();
            let mut connections = Vec::new();
            while !stopped.load(Ordering::SeqCst) && began.elapsed() < Duration::from_secs(120) {
                let Ok((connection, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(20));
                    continue;
                };
                let _ = connection.set_nonblocking(false);
                let (seen, known, counted, noted) = (
                    Arc::clone(&seen),
                    Arc::clone(&known),
                    Arc::clone(&counted),
                    Arc::clone(&noted),
                );
                connections.push(std::thread::spawn(move || {
                    serve(connection, &seen, &known, (&counted, &noted));
                }));
            }
            connections
        });
        Self {
            port,
            asked,
            routes,
            sent,
            left_standing,
            stop,
            serving: Some(serving),
        }
    }

    /// Whether the path of a `BodyChecking` route still existed when its address was asked for.
    fn left_standing(&self) -> bool {
        self.left_standing.load(Ordering::SeqCst)
    }

    /// The address of `path` on this server.
    fn address(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    /// Answers `path` with `route`, in place of an answer it had.
    fn route(&self, path: &str, route: Route) {
        let mut routes = self.routes.lock().expect("a lock");
        routes.retain(|(named, _)| named != path);
        routes.push((path.to_owned(), route));
    }

    /// Every path the server was asked for, in order.
    fn requests(&self) -> Vec<String> {
        self.asked.lock().expect("a lock").clone()
    }

    /// How many bytes the server wrote to the answers of the paths that send more than they say.
    fn sent_beyond_the_body(&self) -> u64 {
        self.sent.load(Ordering::SeqCst)
    }

    /// The variables that point a debug build's `kr` at this server, after proving that both name
    /// it and no other address: a case that cannot show that stops before its first request.
    fn variables(&self) -> [(&'static str, std::ffi::OsString); 2] {
        let address = self.address("/tester/latest.json");
        let base = self.address("/releases");
        assert!(address.starts_with("http://127.0.0.1:"), "{address}");
        assert!(base.starts_with("http://127.0.0.1:"), "{base}");
        [
            ("KR_UPDATE_POINTER_ADDRESS", address.into()),
            ("KR_UPDATE_POINTER_BASE", base.into()),
        ]
    }
}

impl Drop for PointerServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // The accepting thread looks at the flag every few milliseconds, ends and closes the port;
        // it gives the threads of the connections, which end with the flag or at their timeouts.
        if let Some(serving) = self.serving.take()
            && let Ok(connections) = serving.join()
        {
            for connection in connections {
                join_within(connection, CONNECTION_END);
            }
        }
    }
}

/// Reads one request's first line and answers it.
fn serve(
    mut connection: TcpStream,
    asked: &Mutex<Vec<String>>,
    routes: &Mutex<Vec<(String, Route)>>,
    (sent, left_standing): (&AtomicU64, &AtomicBool),
) {
    use std::io::Write as _;

    let _ = connection.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = connection.set_write_timeout(Some(Duration::from_secs(10)));
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") && head.len() < 8192 {
        match connection.read(&mut byte) {
            Ok(1) => head.push(byte[0]),
            _ => return,
        }
    }
    let line = String::from_utf8_lossy(&head).into_owned();
    let path = line
        .lines()
        .next()
        .and_then(|first| first.split_whitespace().nth(1))
        .unwrap_or("")
        .to_owned();
    asked.lock().expect("a lock").push(path.clone());
    let route = routes
        .lock()
        .expect("a lock")
        .iter()
        .find(|(named, _)| *named == path)
        .map(|(_, route)| route.clone());
    match route {
        Some(Route::Body(body)) => {
            let _ = write!(
                connection,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = connection.write_all(&body);
        }
        Some(Route::BodyChecking(body, watched)) => {
            left_standing.store(watched.exists(), Ordering::SeqCst);
            let _ = write!(
                connection,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = connection.write_all(&body);
        }
        Some(Route::BodyAndMore(body, extra)) => {
            let _ = write!(connection, "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n");
            if connection.write_all(&body).is_err() {
                return;
            }
            let chunk = [0u8; 64 * 1024];
            let started = Instant::now();
            let mut left = extra;
            while left > 0 && started.elapsed() < BOUND {
                let size = usize::try_from(left.min(chunk.len() as u64)).expect("a size");
                if connection.write_all(&chunk[..size]).is_err() {
                    break;
                }
                sent.fetch_add(size as u64, Ordering::SeqCst);
                left -= size as u64;
            }
        }
        Some(Route::Redirect(to)) => {
            let _ = write!(
                connection,
                "HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
        }
        Some(Route::Stalled(body)) => {
            let _ = write!(
                connection,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = connection.write_all(&body[..body.len() / 2]);
            let _ = connection.set_read_timeout(Some(Duration::from_millis(100)));
            let started = Instant::now();
            let mut byte = [0u8; 1];
            while started.elapsed() < STALL {
                match connection.read(&mut byte) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) => {}
                    Err(_) => break,
                }
            }
        }
        None => {
            let _ = connection.write_all(
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        }
    }
}

/// The release the host starts with.
fn first() -> Assembled {
    Assembled::at_this_level("0.1.0+aaaaaaaaaaaa", 1)
}

/// The release the pointer names.
fn second() -> Assembled {
    Assembled::at_this_level("0.2.0+bbbbbbbbbbbb", 2)
}

/// A host whose current release is `first`.
fn installed() -> Host {
    // Before any program of the set-up starts: with an address built in, no case may run.
    assert_no_built_in_address();
    let host = Host::bare();
    host.install(&first());
    host
}

/// What an archive is, as the pointer says it: its length and its SHA-256.
struct Packed {
    bytes: Vec<u8>,
    length: u64,
    digest: String,
}

/// `release` packed as an archive in the host's own scratch folder, read back.
fn packed(host: &Host, release: &Assembled) -> Packed {
    let file = host.scratch("archives").join(format!(
        "{}.tar.gz",
        release.name().as_str().replace('+', "-")
    ));
    release.archive(&file);
    let bytes = std::fs::read(&file).expect("the archive");
    Packed {
        length: bytes.len() as u64,
        digest: hex_of(&file_digest(&file)),
        bytes,
    }
}

/// The path of the archive of `release` for this system, under the base the server names.
fn archive_path(release: &str) -> String {
    let tag = release.replace('+', "%2B");
    format!(
        "/releases/host/v{tag}/kalareach-{}-{tag}.tar.gz",
        this_target()
    )
}

/// The pointer for `release` at `sequence`, as a release cut writes it, with the address of each
/// archive made under `base`.
fn pointer(base: &str, release: &str, sequence: u64, length: u64, digest: &str) -> String {
    let tag = release.replace('+', "%2B");
    let entries: Vec<String> = [
        "aarch64-apple-darwin",
        "x86_64-apple-darwin",
        "aarch64-unknown-linux-gnu",
        "x86_64-unknown-linux-gnu",
    ]
    .iter()
    .map(|target| {
        format!(
            "    \"{target}\": {{\n      \"url\": \"{base}/host/v{tag}/kalareach-{target}-{tag}.tar.gz\",\n      \"length\": {length},\n      \"sha256\": \"{digest}\"\n    }}"
        )
    })
    .collect();
    format!(
        "{{\n  \"schema\": 1,\n  \"release\": \"{release}\",\n  \"sequence\": {sequence},\n  \"targets\": {{\n{}\n  }}\n}}\n",
        entries.join(",\n")
    )
}

/// That this build holds no address of the pointer, so that no case can reach a real one: the
/// debug variables name the only place a program of this build reads. Checked before any program
/// starts.
fn assert_no_built_in_address() {
    assert!(
        option_env!("KR_TESTER_POINTER_ADDRESS").is_none(),
        "this build holds the address of a pointer, so a case could reach the real site"
    );
}

/// `kr host update` with no archive, as a person runs it, reading the pointer at `variables`.
fn update(host: &Host, variables: &[(&str, std::ffi::OsString)]) -> (Output, Value) {
    assert_no_built_in_address();
    let set: Vec<(&str, &std::ffi::OsStr)> = variables
        .iter()
        .map(|(name, value)| (*name, value.as_os_str()))
        .collect();
    host.kr_json_with(&set, &["host", "update", "--json"])
}

fn words(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// Asserts that a refused update left the host as it was: `current` still current, and `refused`
/// nowhere in the store, with nothing left in the staging area.
fn assert_not_admitted(host: &Host, current: &Assembled, refused: &Assembled) {
    assert_eq!(
        host.store.current().expect("reads"),
        Some(current.name().clone()),
        "the current release is as it was"
    );
    assert!(
        !host.store.release_directory(refused.name()).exists(),
        "the refused release was not admitted into the store"
    );
    let left: Vec<_> = std::fs::read_dir(host.store.staging())
        .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
        .unwrap_or_default();
    assert!(left.is_empty(), "the staging area holds {left:?}");
}

/// A host, a server that serves the pointer for `second` and its archive, and what they say.
fn offered(sequence: u64, release: &str) -> (Host, PointerServer, Packed) {
    let host = installed();
    let archive = packed(&host, &second());
    let server = PointerServer::start();
    let text = pointer(
        &server.address("/releases"),
        release,
        sequence,
        archive.length,
        &archive.digest,
    );
    server.route("/tester/latest.json", Route::Body(text.into_bytes()));
    server.route(
        &archive_path(second().name().as_str()),
        Route::Body(archive.bytes.clone()),
    );
    (host, server, archive)
}

/// KR-REQ-26.09: with no archive and no update channel, the host reads the pointer, downloads the
/// archive it names, checks the signed manifest as an archive named by hand is checked, and takes
/// the release.
#[test]
fn a_newer_release_that_the_pointer_names_is_downloaded_and_installed() {
    let (host, server, _archive) = offered(2, second().name().as_str());
    let (output, said) = update(&host, &server.variables());
    assert!(output.status.success(), "{said} {}", words(&output));
    assert_eq!(said["target"], second().name().as_str(), "{said}");
    assert_eq!(
        host.store.current().expect("reads"),
        Some(second().name().clone())
    );
    assert_eq!(
        server.requests(),
        vec![
            "/tester/latest.json".to_owned(),
            archive_path(second().name().as_str())
        ]
    );
}

/// KR-REQ-26.09: what an earlier download of the pointer left behind, because the run was stopped,
/// is removed under the update lock before the next archive is asked for, not after it.
#[test]
fn a_stopped_download_is_removed_before_the_next_one_starts() {
    assert_no_built_in_address();
    let (host, server, archive) = offered(2, second().name().as_str());
    let left = host
        .store
        .staging()
        .join(format!("{}.channel", kr_ipc::new_uuid()));
    kr_ipc::paths::create_private_tree(host.store.root(), &left)
        .expect("the folder an earlier download left");
    std::fs::write(left.join("release.tar.gz"), b"half of an archive").expect("half an archive");
    assert!(left.exists(), "the control: it stands before the run");
    server.route(
        &archive_path(second().name().as_str()),
        Route::BodyChecking(archive.bytes, left.clone()),
    );
    let (output, said) = update(&host, &server.variables());
    assert!(output.status.success(), "{said} {}", words(&output));
    assert!(
        !server.left_standing(),
        "the folder was still there when the next archive was asked for"
    );
    assert!(!left.exists(), "and it is gone after the run");
}

/// KR-REQ-26.09: the removal before a download looks at each entry without following a link. A link
/// of such a name that leads to a folder outside the staging area is left as it is, and so is the
/// folder and the file in it, whose mode is the one the case gave it; the run says it left the link.
/// A real download folder that holds a link to the same folder is removed, and the link with it,
/// without a step into the folder it leads to.
#[cfg(unix)]
#[test]
fn a_link_among_the_abandoned_downloads_is_left_and_not_followed() {
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    assert_no_built_in_address();
    let (host, server, _archive) = offered(2, second().name().as_str());
    let outside = host.scratch("outside-the-staging-area");
    let sentinel = outside.join("sentinel");
    std::fs::write(&sentinel, b"not a download").expect("a file outside");
    std::fs::set_permissions(&sentinel, std::fs::Permissions::from_mode(0o444))
        .expect("the file's mode");
    std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o755))
        .expect("the folder's mode");
    let link = host
        .store
        .staging()
        .join(format!("{}.channel", kr_ipc::new_uuid()));
    symlink(&outside, &link).expect("a link named like a download's folder");
    // A real download folder, which the removal takes, that holds a link to the same outside folder.
    let real = host
        .store
        .staging()
        .join(format!("{}.channel", kr_ipc::new_uuid()));
    kr_ipc::paths::create_private_tree(host.store.root(), &real)
        .expect("a folder like the one a download leaves");
    symlink(&outside, real.join("inside")).expect("a link inside a download's folder");
    assert!(
        std::fs::symlink_metadata(real.join("inside"))
            .is_ok_and(|about| about.file_type().is_symlink()),
        "the control: the link stands inside the real folder"
    );
    // What the run is held to, as plain values: a path that is gone reads as none.
    let mode_of = |path: &std::path::Path| {
        std::fs::metadata(path)
            .ok()
            .map(|about| about.permissions().mode() & 0o777)
    };
    assert_eq!(
        mode_of(&sentinel),
        Some(0o444),
        "the control: the file's mode"
    );

    let (output, said) = update(&host, &server.variables());
    assert!(output.status.success(), "{said} {}", words(&output));
    let link_stands =
        std::fs::symlink_metadata(&link).is_ok_and(|about| about.file_type().is_symlink());
    assert!(link_stands, "the link is left");
    assert!(
        std::fs::symlink_metadata(&real).is_err(),
        "the real download folder is removed"
    );
    assert_eq!(
        std::fs::read(&sentinel).ok().as_deref(),
        Some(&b"not a download"[..]),
        "the file outside is as it was"
    );
    assert_eq!(
        mode_of(&sentinel),
        Some(0o444),
        "the file's mode is as it was"
    );
    assert_eq!(
        mode_of(&outside),
        Some(0o755),
        "the folder's mode is as it was"
    );
    assert!(
        said["not_removed"]
            .to_string()
            .contains("not the folder of a download"),
        "the run says that it left the link: {said}"
    );
}

/// Runs `kr` of the host's current release with `arguments`, its standard output and standard error
/// in pipes and no input, and the variables that point it at the case's own server.
fn kr_in_pipes(
    host: &Host,
    variables: &[(&str, std::ffi::OsString)],
    arguments: &[&str],
) -> Output {
    assert_no_built_in_address();
    let set: Vec<(&str, &std::ffi::OsStr)> = variables
        .iter()
        .map(|(name, value)| (*name, value.as_os_str()))
        .collect();
    host.kr_json_with(&set, arguments).0
}

/// A host that the person was told about, current at the first release, and a server that serves a
/// pointer naming the second: a notice that were not silent would read it and say that a newer
/// release is out.
fn told_and_offered() -> (Host, PointerServer) {
    let (host, server, _archive) = offered(2, second().name().as_str());
    kr_cli::update_notice::mark_told(host.tree.paths().state_root())
        .expect("the mark that setup writes");
    let mark = host
        .tree
        .paths()
        .state_root()
        .join("update-notice")
        .join("told");
    assert!(mark.is_file(), "the control: the person was told");
    (host, server)
}

/// The words of the notice's line, which no run in a pipe says.
const NOTICE: &str = "A newer KalaReach host is out";

/// KR-REQ-26.09: the notice on the real path of a program. An ordinary command whose standard output
/// and standard error are pipes asks the pointer for nothing and says nothing, though the person was
/// told and the pointer names a newer release. The terminal tests are the process's own: the case
/// has no terminal to stand at, so the arm of a run at two terminals is a named limit.
#[test]
fn a_command_with_its_output_in_pipes_reads_no_pointer_and_says_nothing() {
    let (host, server) = told_and_offered();
    let output = kr_in_pipes(&host, &server.variables(), &["host", "versions"]);
    assert!(output.status.success(), "{}", words(&output));
    assert!(
        server.requests().is_empty(),
        "the pointer was asked for: {:?}",
        server.requests()
    );
    assert!(!words(&output).contains(NOTICE), "{}", words(&output));
}

/// KR-REQ-26.09: the call that an agent's hook makes, run as a program with its output in pipes,
/// asks the pointer for nothing and says nothing. The pipe silences the notice before the hook's own
/// rule is asked, so this case shows that the call ends with the hook's own status, 0, and that
/// nothing is read or said in a pipe, and it cannot tell the hook's rule from the pipe's; the hook's
/// rule, which holds at a terminal too, is held by the pure case of the notice.
#[test]
fn the_agent_hook_with_its_output_in_pipes_reads_no_pointer_and_says_nothing() {
    let (host, server) = told_and_offered();
    let output = kr_in_pipes(
        &host,
        &server.variables(),
        &["agent", "hook", "claude-code"],
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "the call ends with the hook's own status: {}",
        words(&output)
    );
    assert!(
        server.requests().is_empty(),
        "the pointer was asked for: {:?}",
        server.requests()
    );
    assert!(!words(&output).contains(NOTICE), "{}", words(&output));
}

/// KR-REQ-26.09: an archive whose SHA-256 is not the pointer's stops before the hand-over: the
/// archive was downloaded, nothing of it was unpacked, and the store is as it was.
#[test]
fn a_wrong_sha256_stops_before_the_hand_over() {
    let host = installed();
    let archive = packed(&host, &second());
    let server = PointerServer::start();
    // The archive's digest is not the same in every run, so its last digit can be 0: the wrong
    // digest changes that digit to a different one, whatever it is.
    let other = if archive.digest.ends_with('0') {
        '1'
    } else {
        '0'
    };
    let wrong = format!("{}{other}", &archive.digest[..63]);
    assert_ne!(wrong, archive.digest);
    server.route(
        "/tester/latest.json",
        Route::Body(
            pointer(
                &server.address("/releases"),
                second().name().as_str(),
                2,
                archive.length,
                &wrong,
            )
            .into_bytes(),
        ),
    );
    server.route(
        &archive_path(second().name().as_str()),
        Route::Body(archive.bytes),
    );
    let (output, said) = update(&host, &server.variables());
    assert!(!output.status.success(), "{said} {}", words(&output));
    assert!(
        words(&output).contains("its SHA-256 differs"),
        "the refusal is the digest's: {}",
        words(&output)
    );
    assert!(
        server
            .requests()
            .contains(&archive_path(second().name().as_str())),
        "the archive was downloaded"
    );
    assert_not_admitted(&host, &first(), &second());
}

/// KR-REQ-26.09: an archive longer than the pointer says is cut where it passes that length and
/// refused: the server that keeps sending is left behind, and nothing is unpacked.
#[test]
fn a_longer_archive_than_the_pointer_says_is_cut_and_refused() {
    let host = installed();
    let archive = packed(&host, &second());
    let server = PointerServer::start();
    server.route(
        "/tester/latest.json",
        Route::Body(
            pointer(
                &server.address("/releases"),
                second().name().as_str(),
                2,
                archive.length,
                &archive.digest,
            )
            .into_bytes(),
        ),
    );
    let more = 64 * 1024 * 1024;
    server.route(
        &archive_path(second().name().as_str()),
        Route::BodyAndMore(archive.bytes, more),
    );
    let (output, said) = update(&host, &server.variables());
    assert!(!output.status.success(), "{said} {}", words(&output));
    assert!(
        words(&output).contains("longer than the pointer says"),
        "{}",
        words(&output)
    );
    assert!(
        server.sent_beyond_the_body() < more / 2,
        "the server was left behind after {} of {more} bytes",
        server.sent_beyond_the_body()
    );
    assert_not_admitted(&host, &first(), &second());
}

/// KR-REQ-26.09: a pointer that is longer than the host reads, from a server that declares no
/// length and keeps sending, is cut where it passes the bound and refused: the server that keeps
/// sending is left behind, and no archive is asked for.
#[test]
fn a_pointer_longer_than_the_bound_with_no_length_is_cut_and_refused() {
    let host = installed();
    let server = PointerServer::start();
    let more = 64 * 1024 * 1024;
    server.route(
        "/tester/latest.json",
        Route::BodyAndMore(b"{\"schema\": 1, ".to_vec(), more),
    );
    let (output, said) = update(&host, &server.variables());
    assert!(!output.status.success(), "{said} {}", words(&output));
    assert!(
        words(&output).contains("longer than this host reads"),
        "{}",
        words(&output)
    );
    assert!(
        server.sent_beyond_the_body() < more / 2,
        "the server was left behind after {} of {more} bytes",
        server.sent_beyond_the_body()
    );
    assert_eq!(
        server.requests(),
        vec!["/tester/latest.json".to_owned()],
        "no archive was asked for"
    );
    assert_not_admitted(&host, &first(), &second());
}

/// KR-REQ-26.09: an archive that stops arriving is given up at the silence limit and refused. The
/// debug variable of the update channel's reads shortens the limit, and the server holds the
/// connection for far longer, so that only the limit can end the wait with these words.
#[test]
fn an_archive_that_goes_silent_is_given_up_at_the_silence_limit() {
    let (host, server, archive) = offered(2, second().name().as_str());
    server.route(
        &archive_path(second().name().as_str()),
        Route::Stalled(archive.bytes),
    );
    let mut variables = server.variables().to_vec();
    variables.push(("KR_UPDATE_CHANNEL_IDLE_MS", "500".into()));
    let (output, said) = update(&host, &variables);
    assert!(!output.status.success(), "{said} {}", words(&output));
    assert!(
        words(&output).contains("stopped arriving"),
        "{}",
        words(&output)
    );
    assert_not_admitted(&host, &first(), &second());
}

/// KR-REQ-26.09: an archive address that is not the one the release has under the fixed base is
/// refused, and the address is never asked for.
#[test]
fn an_archive_address_outside_the_fixed_base_is_refused() {
    let host = installed();
    let archive = packed(&host, &second());
    let server = PointerServer::start();
    server.route(
        "/tester/latest.json",
        Route::Body(
            pointer(
                &server.address("/elsewhere"),
                second().name().as_str(),
                2,
                archive.length,
                &archive.digest,
            )
            .into_bytes(),
        ),
    );
    let outside = archive_path(second().name().as_str()).replacen("/releases/", "/elsewhere/", 1);
    server.route(&outside, Route::Body(archive.bytes));
    let (output, said) = update(&host, &server.variables());
    assert!(!output.status.success(), "{said} {}", words(&output));
    assert_eq!(
        server.requests(),
        vec!["/tester/latest.json".to_owned()],
        "only the pointer was asked for"
    );
    assert_not_admitted(&host, &first(), &second());
}

/// KR-REQ-26.09: an archive's download that is redirected to an `http` address is refused, and the
/// address it was sent to is never asked for.
#[test]
fn a_redirect_to_http_is_refused() {
    let host = installed();
    let archive = packed(&host, &second());
    let server = PointerServer::start();
    server.route(
        "/tester/latest.json",
        Route::Body(
            pointer(
                &server.address("/releases"),
                second().name().as_str(),
                2,
                archive.length,
                &archive.digest,
            )
            .into_bytes(),
        ),
    );
    server.route(
        &archive_path(second().name().as_str()),
        Route::Redirect(server.address("/objects/archive.tar.gz")),
    );
    server.route("/objects/archive.tar.gz", Route::Body(archive.bytes));
    let (output, said) = update(&host, &server.variables());
    assert!(!output.status.success(), "{said} {}", words(&output));
    assert!(
        !server
            .requests()
            .contains(&"/objects/archive.tar.gz".to_owned()),
        "the redirect to http was not followed: {:?}",
        server.requests()
    );
    assert_not_admitted(&host, &first(), &second());
}

/// KR-REQ-26.09: the manifest of the archive that was downloaded is held to the pointer's release.
/// An archive of one release under the name of another is refused after the signed manifest was
/// checked, and nothing of it is admitted.
#[test]
fn a_manifest_that_names_another_release_than_the_pointer_is_refused() {
    // The sequence stays the archive's own, so that only the release differs.
    let (host, server, archive) = offered(2, "0.3.0+cccccccccccc");
    server.route(
        &archive_path("0.3.0+cccccccccccc"),
        Route::Body(archive.bytes),
    );
    let (output, said) = update(&host, &server.variables());
    assert!(!output.status.success(), "{said} {}", words(&output));
    assert!(
        server
            .requests()
            .contains(&archive_path("0.3.0+cccccccccccc")),
        "the archive was downloaded"
    );
    assert_not_admitted(&host, &first(), &second());
}

/// KR-REQ-26.09: the same for the sequence: a pointer that says a larger sequence than the archive's
/// manifest is refused.
#[test]
fn a_manifest_that_names_another_sequence_than_the_pointer_is_refused() {
    let (host, server, _archive) = offered(9, second().name().as_str());
    let (output, said) = update(&host, &server.variables());
    assert!(!output.status.success(), "{said} {}", words(&output));
    assert!(
        server
            .requests()
            .contains(&archive_path(second().name().as_str())),
        "the archive was downloaded"
    );
    assert_not_admitted(&host, &first(), &second());
}

/// KR-REQ-26.09: a pointer that names an older release than the current one cannot roll a host
/// back: the update finds nothing newer, asks for no archive and changes nothing.
#[test]
fn a_pointer_that_names_an_older_release_changes_nothing() {
    assert_no_built_in_address();
    let host = Host::bare();
    host.install(&second());
    let archive = packed(&host, &first());
    let server = PointerServer::start();
    server.route(
        "/tester/latest.json",
        Route::Body(
            pointer(
                &server.address("/releases"),
                first().name().as_str(),
                1,
                archive.length,
                &archive.digest,
            )
            .into_bytes(),
        ),
    );
    server.route(
        &archive_path(first().name().as_str()),
        Route::Body(archive.bytes),
    );
    let (output, said) = update(&host, &server.variables());
    assert!(output.status.success(), "{said} {}", words(&output));
    assert_eq!(
        host.store.current().expect("reads"),
        Some(second().name().clone()),
        "the host was not rolled back"
    );
    assert_eq!(
        server.requests(),
        vec!["/tester/latest.json".to_owned()],
        "no archive was asked for"
    );
}

/// KR-REQ-26.09: a build that holds no address of the pointer reads nothing: with the base named
/// and no address, the update has no source, says so, and the server is never asked.
#[test]
fn a_build_with_no_address_reads_nothing() {
    let host = installed();
    let server = PointerServer::start();
    let base = server.address("/releases");
    assert!(base.starts_with("http://127.0.0.1:"), "{base}");
    let (output, said) = update(&host, &[("KR_UPDATE_POINTER_BASE", base.into())]);
    assert!(!output.status.success(), "{said} {}", words(&output));
    assert!(
        server.requests().is_empty(),
        "nothing was read: {:?}",
        server.requests()
    );
    assert_eq!(
        host.store.current().expect("reads"),
        Some(first().name().clone())
    );
}
