// A channel as an update channel serves one: the signed metadata and the releases it names, and a

// small server on loopback that serves them and records what it was asked for. The repository is

// built with the update library's own editor, signed with the keys of this suite's channel root.

use std::io::Read as _;
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};

/// What the server does with the answer to a request for a release.
#[derive(Clone, Copy, PartialEq)]
enum Serving {
    /// Sends it whole.
    Whole,
    /// Sends half of it and ends the connection.
    CutHalfway,
    /// Sends half of it and then sends nothing for as long as the connection lasts.
    StallHalfway,
    /// Sends the first 64 kilobytes a kilobyte at a time, never silent for long, and then the
    /// rest at once: a release that takes longer than a total allows, whatever the silence allows.
    Trickle,
}

/// A server on loopback for the files of one channel, under `files`, at `/channel/`.
struct ChannelServer {
    files: PathBuf,
    port: u16,
    asked: Arc<Mutex<Vec<String>>>,
    serving: Arc<Mutex<Serving>>,
    stop: Arc<AtomicBool>,
}

impl ChannelServer {
    fn start(files: &Path) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback listener");
        let port = listener.local_addr().expect("an address").port();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let serving = Arc::new(Mutex::new(Serving::Whole));
        let stop = Arc::new(AtomicBool::new(false));
        let (folder, seen, how, stopped) = (
            files.to_path_buf(),
            Arc::clone(&asked),
            Arc::clone(&serving),
            Arc::clone(&stop),
        );
        std::thread::spawn(move || {
            for connection in listener.incoming() {
                if stopped.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(connection) = connection else {
                    continue;
                };
                let (folder, seen) = (folder.clone(), Arc::clone(&seen));
                let how = *how.lock().expect("a lock");
                std::thread::spawn(move || answer(connection, &folder, &seen, how));
            }
        });
        Self {
            files: files.to_path_buf(),
            port,
            asked,
            serving,
            stop,
        }
    }

    /// The address a host names as its channel.
    fn address(&self) -> String {
        format!("http://127.0.0.1:{}/channel", self.port)
    }

    fn serve(&self, how: Serving) {
        *self.serving.lock().expect("a lock") = how;
    }

    /// Every path the server was asked for.
    fn requests(&self) -> Vec<String> {
        self.asked.lock().expect("a lock").clone()
    }

    /// The paths of the releases it was asked for.
    fn releases_asked_for(&self) -> Vec<String> {
        self.requests()
            .into_iter()
            .filter(|path| path.contains("/targets/"))
            .collect()
    }

    /// Whether any release was asked for.
    fn asked_for_a_release(&self) -> bool {
        !self.releases_asked_for().is_empty()
    }
}

impl Drop for ChannelServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Wakes the accepting thread, which then ends and closes the port.
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        let _ = &self.files;
    }
}

/// A proxy on loopback that answers the requests that it asks for a login, as a proxy of a company
/// does, and records the first line of each request. It asks for a login at every request, or,
/// where it passes the channel's files on, only at the requests that its `asks` names.
struct AskingProxy {
    port: u16,
    asked: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
}

impl AskingProxy {
    /// A proxy that asks for a login at every request.
    fn start() -> Self {
        Self::start_passing(None, |_| true)
    }

    /// A proxy that passes the requests for metadata on to the channel's server at `channel`, a
    /// port on loopback, and asks for a login at each request for a release.
    fn passing_metadata_to(channel: u16) -> Self {
        Self::start_passing(Some(channel), |line| line.contains("/targets/"))
    }

    /// A proxy that passes every request on to the channel's server at `channel`, a port on
    /// loopback, except the request for a next version of the root, at which it asks for a login.
    /// The library takes that refusal as the end of the chain of roots and goes on.
    fn asking_only_for_a_next_root(channel: u16) -> Self {
        Self::start_passing(Some(channel), |line| line.contains(".root.json"))
    }

    /// `channel` is where the requests that `asks` does not name are passed on to; none passes
    /// nothing on.
    fn start_passing(channel: Option<u16>, asks: fn(&str) -> bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback listener");
        let port = listener.local_addr().expect("an address").port();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (seen, stopped) = (Arc::clone(&asked), Arc::clone(&stop));
        std::thread::spawn(move || {
            for connection in listener.incoming() {
                if stopped.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(mut connection) = connection else {
                    continue;
                };
                let seen = Arc::clone(&seen);
                std::thread::spawn(move || {
                    let Some(head) = request_head(&mut connection) else {
                        return;
                    };
                    let line = head.lines().next().unwrap_or_default().to_owned();
                    seen.lock().expect("a lock").push(line.clone());
                    if let Some(port) = channel.filter(|_| !asks(&line)) {
                        pass_on(&mut connection, port, &line);
                        return;
                    }
                    let _ = connection.write_all(
                        b"HTTP/1.1 407 Proxy Authentication Required\r\n\
                          Proxy-Authenticate: Basic realm=\"proxy\"\r\n\
                          Content-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                });
            }
        });
        Self { port, asked, stop }
    }

    /// The address a host names as its proxy.
    fn address(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// The first line of each request the proxy was sent.
    fn requests(&self) -> Vec<String> {
        self.asked.lock().expect("a lock").clone()
    }
}

impl Drop for AskingProxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
    }
}

/// Passes the request that `line` begins on to the channel's server at `port` on loopback, as a
/// proxy does, and hands its answer back.
fn pass_on(connection: &mut TcpStream, port: u16, line: &str) {
    let url = line.split_whitespace().nth(1).unwrap_or("/");
    let path = url.find("/channel/").map_or("/", |at| &url[at..]);
    let Ok(mut upstream) = TcpStream::connect(("127.0.0.1", port)) else {
        return;
    };
    let _ = write!(
        upstream,
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
    );
    let _ = std::io::copy(&mut upstream, connection);
}

/// The path a request names, with its percent-encoding read.
fn percent_decoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let escaped = (bytes[at] == b'%' && at + 2 < bytes.len())
            .then(|| std::str::from_utf8(&bytes[at + 1..at + 3]).ok())
            .flatten()
            .and_then(|digits| u8::from_str_radix(digits, 16).ok());
        match escaped {
            Some(byte) => {
                decoded.push(byte);
                at += 3;
            }
            None => {
                decoded.push(bytes[at]);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

/// Reads a request's head, up to its empty line; none when the connection ended before it.
fn request_head(connection: &mut TcpStream) -> Option<String> {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if connection.read(&mut byte).unwrap_or(0) == 0 {
            return None;
        }
        head.push(byte[0]);
    }
    Some(String::from_utf8_lossy(&head).into_owned())
}

/// Answers one request for a file of the channel.
fn answer(mut connection: TcpStream, files: &Path, asked: &Mutex<Vec<String>>, how: Serving) {
    let Some(head) = request_head(&mut connection) else {
        return;
    };
    let path = head.split_whitespace().nth(1).unwrap_or("/").to_owned();
    asked.lock().expect("a lock").push(path.clone());
    let decoded = percent_decoded(&path);
    let relative = decoded.strip_prefix("/channel/").unwrap_or("");
    let body = (!relative.is_empty() && !relative.contains(".."))
        .then(|| std::fs::read(files.join(relative)).ok())
        .flatten();
    let Some(body) = body else {
        let _ = connection
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return;
    };
    let _ = write!(
        connection,
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    if relative.starts_with("targets/") && how == Serving::Trickle {
        let slow = body.len().min(64 * 1024);
        for piece in body[..slow].chunks(1024) {
            if connection.write_all(piece).is_err() {
                return;
            }
            let _ = connection.flush();
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = connection.write_all(&body[slow..]);
        return;
    }
    if relative.starts_with("targets/") && how != Serving::Whole {
        let _ = connection.write_all(&body[..body.len() / 2]);
        let _ = connection.flush();
        if how == Serving::StallHalfway {
            std::thread::sleep(Duration::from_secs(20));
        }
        return;
    }
    let _ = connection.write_all(&body);
}

/// One of the keys that sign a channel's metadata, built again from its document each time it
/// signs.
#[derive(Debug)]
struct MetadataKey(Vec<u8>);

#[tough::async_trait]
impl tough::key_source::KeySource for MetadataKey {
    async fn as_sign(
        &self,
    ) -> Result<Box<dyn tough::sign::Sign>, Box<dyn std::error::Error + Send + Sync + 'static>>
    {
        Ok(Box::new(
            Ed25519KeyPair::from_pkcs8(&self.0).expect("a key pair"),
        ))
    }

    async fn write(
        &self,
        _value: &str,
        _key_id_hex: &str,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync + 'static>> {
        Ok(())
    }
}

/// One entry of a channel as a test signs it: the file's name under `targets/`, the release, the
/// sequence and the platform it states, the release whose archive the file holds, and how many bytes
/// more than the file holds its signed length claims (none for an honest entry; the digest is the
/// file's own).
struct Signed<'a> {
    file: String,
    release: String,
    sequence: u64,
    platform: String,
    archive: &'a Assembled,
    claims_more: u64,
    /// How many bytes of text the entry's `custom` words carry beyond the three the picker reads,
    /// which makes the signed targets document that long.
    padding: usize,
}

impl<'a> Signed<'a> {
    /// The entry a channel publishes for `release`, whose name and words all agree.
    fn honest(release: &'a Assembled) -> Self {
        let platform = kr_cli::update::release::this_target();
        Self {
            file: format!("kalareach-{platform}-{}.tar.gz", release.name()),
            release: release.name().to_string(),
            sequence: release.manifest.sequence.get(),
            platform: platform.to_owned(),
            archive: release,
            claims_more: 0,
            padding: 0,
        }
    }
}

/// Publishes `releases` as a channel in `files`: their archives under `targets/`, and metadata at
/// `version` that expires at `expires`, signed for the root every release of this suite carries.
fn publish_channel(files: &Path, releases: &[&Assembled], version: u64, expires: &str) {
    let entries: Vec<_> = releases
        .iter()
        .map(|release| Signed::honest(release))
        .collect();
    publish_entries(files, &entries, version, expires);
}

/// As [`publish_channel`], with each entry as it is given.
fn publish_entries(files: &Path, signed: &[Signed<'_>], version: u64, expires: &str) {
    publish_entries_and_role(files, signed, &[], version, expires);
}

/// An entry of a channel as the editor signs it, with the file it names written under `targets/`.
struct Staged {
    file: String,
    path: PathBuf,
    sequence: u64,
    release: String,
    platform: String,
    claims_more: u64,
    padding: usize,
}

impl Staged {
    /// The entry the editor signs for `entry`, whose archive is written to `targets`.
    fn of(entry: &Signed<'_>, targets: &Path) -> Self {
        let path = targets.join(&entry.file);
        entry.archive.archive(&path);
        Self {
            file: entry.file.clone(),
            path,
            sequence: entry.sequence,
            release: entry.release.clone(),
            platform: entry.platform.clone(),
            claims_more: entry.claims_more,
            padding: entry.padding,
        }
    }

    /// The signed words of the entry: the file's own length and digest, and what its `custom` says.
    async fn target(&self) -> tough::schema::Target {
        let mut target = tough::schema::Target::from_path(&self.path)
            .await
            .expect("a target");
        target.length += self.claims_more;
        target.custom = HashMap::from([
            ("release".to_owned(), Value::from(self.release.as_str())),
            ("sequence".to_owned(), Value::from(self.sequence)),
            ("target".to_owned(), Value::from(self.platform.as_str())),
        ]);
        if self.padding > 0 {
            target
                .custom
                .insert("padding".to_owned(), Value::from("x".repeat(self.padding)));
        }
        target
    }
}

/// As [`publish_entries`], and a role that the top role delegates to lists `delegated` as well, each
/// under the file name the top role may list too: the library finds the top role's entry for such
/// a name, and a walk over every entry of every role finds both.
fn publish_entries_and_role(
    files: &Path,
    signed: &[Signed<'_>],
    delegated: &[Signed<'_>],
    version: u64,
    expires: &str,
) {
    let targets = files.join("targets");
    let metadata = files.join("metadata");
    std::fs::create_dir_all(&targets).expect("a folder");
    std::fs::create_dir_all(&metadata).expect("a folder");
    let root = files.join("root.json");
    std::fs::write(&root, the_root()).expect("a root");
    let entries: Vec<Staged> = signed
        .iter()
        .map(|entry| Staged::of(entry, &targets))
        .collect();
    let listed_again: Vec<Staged> = delegated
        .iter()
        .map(|entry| Staged::of(entry, &targets))
        .collect();
    let expires: jiff::Timestamp = expires.parse().expect("a time");
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                tokio::runtime::Builder::new_current_thread()
                    .build()
                    .expect("a runtime")
                    .block_on(async {
                        let mut editor = tough::editor::RepositoryEditor::new(&root)
                            .await
                            .expect("an editor");
                        let version = NonZeroU64::new(version).expect("a version");
                        editor
                            .targets_version(version)
                            .expect("a version")
                            .targets_expires(expires)
                            .expect("an expiry")
                            .snapshot_version(version)
                            .snapshot_expires(expires)
                            .timestamp_version(version)
                            .timestamp_expires(expires);
                        let sources: Vec<Box<dyn tough::key_source::KeySource>> = keys()
                            .metadata_documents
                            .iter()
                            .map(|document| {
                                Box::new(MetadataKey(document.clone()))
                                    as Box<dyn tough::key_source::KeySource>
                            })
                            .collect();
                        for entry in &entries {
                            editor
                                .add_target(entry.file.as_str(), entry.target().await)
                                .expect("added");
                        }
                        if !listed_again.is_empty() {
                            let names = listed_again
                                .iter()
                                .map(|entry| {
                                    tough::schema::PathPattern::new(entry.file.as_str())
                                        .expect("a pattern")
                                })
                                .collect();
                            editor
                                .delegate_role(
                                    "listed",
                                    &sources,
                                    tough::schema::PathSet::Paths(names),
                                    false,
                                    NonZeroU64::new(1).expect("a threshold"),
                                    expires,
                                    version,
                                )
                                .await
                                .expect("a delegated role")
                                .sign_targets_editor(&sources)
                                .await
                                .expect("the top role signed")
                                .change_delegated_targets("listed")
                                .expect("the delegated role")
                                .targets_version(version)
                                .expect("a version")
                                .targets_expires(expires)
                                .expect("an expiry");
                            for entry in &listed_again {
                                editor
                                    .add_target(entry.file.as_str(), entry.target().await)
                                    .expect("added");
                            }
                            editor
                                .sign_targets_editor(&sources)
                                .await
                                .expect("the delegated role signed")
                                .change_delegated_targets("targets")
                                .expect("the top role")
                                .targets_version(version)
                                .expect("a version")
                                .targets_expires(expires)
                                .expect("an expiry");
                        }
                        editor
                            .sign(&sources)
                            .await
                            .expect("signed")
                            .write(&metadata)
                            .await
                            .expect("written");
                    });
            })
            .join()
            .expect("the channel was published");
    });
}

/// The time the channels of this suite expire at, which is never inside a test.
const FAR: &str = "2099-01-01T00:00:00Z";

/// Names `source` as the update channel in the host's configuration document, as the command that
/// chooses automatic updates leaves it.
fn choose_channel(host: &Host, source: &str) {
    write_the_channel(host, source, None);
}

/// As [`choose_channel`], with the document also naming `proxy` as the proxy this host goes through.
fn choose_channel_through(host: &Host, source: &str, proxy: &str) {
    write_the_channel(host, source, Some(proxy));
}

fn write_the_channel(host: &Host, source: &str, proxy: Option<&str>) {
    let path = host.tree.environment().state_dir().join("config.json");
    std::fs::create_dir_all(path.parent().expect("a folder")).expect("a folder");
    let mut document = serde_json::json!({
        "level": 10,
        "updates": { "policy": "automatic", "source": source },
    });
    if let Some(proxy) = proxy {
        document["network"] = serde_json::json!({ "proxy_url": proxy });
    }
    std::fs::write(&path, serde_json::to_vec(&document).expect("a document")).expect("written");
    #[cfg(unix)]
    std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600))
        .expect("a mode");
}
