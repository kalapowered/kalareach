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

    /// Whether any release was asked for.
    fn asked_for_a_release(&self) -> bool {
        self.asked
            .lock()
            .expect("a lock")
            .iter()
            .any(|path| path.contains("/targets/"))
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

/// Answers one request for a file of the channel.
fn answer(mut connection: TcpStream, files: &Path, asked: &Mutex<Vec<String>>, how: Serving) {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if connection.read(&mut byte).unwrap_or(0) == 0 {
            return;
        }
        head.push(byte[0]);
    }
    let head = String::from_utf8_lossy(&head).into_owned();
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

/// Publishes `releases` as a channel in `files`: their archives under `targets/`, and metadata at
/// `version` that expires at `expires`, signed for the root every release of this suite carries.
fn publish_channel(files: &Path, releases: &[&Assembled], version: u64, expires: &str) {
    let targets = files.join("targets");
    let metadata = files.join("metadata");
    std::fs::create_dir_all(&targets).expect("a folder");
    std::fs::create_dir_all(&metadata).expect("a folder");
    let root = files.join("root.json");
    std::fs::write(&root, the_root()).expect("a root");
    let platform = kr_cli::update::release::this_target();
    let mut entries = Vec::new();
    for release in releases {
        let name = format!("kalareach-{platform}-{}.tar.gz", release.name());
        let path = targets.join(&name);
        release.archive(&path);
        entries.push((
            name,
            path,
            release.manifest.sequence.get(),
            release.name().to_string(),
        ));
    }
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
                        for (name, path, sequence, release) in &entries {
                            let mut target = tough::schema::Target::from_path(path)
                                .await
                                .expect("a target");
                            target.custom = HashMap::from([
                                ("release".to_owned(), Value::from(release.as_str())),
                                ("sequence".to_owned(), Value::from(*sequence)),
                                ("target".to_owned(), Value::from(platform)),
                            ]);
                            editor.add_target(name.as_str(), target).expect("added");
                        }
                        let sources: Vec<Box<dyn tough::key_source::KeySource>> = keys()
                            .metadata_documents
                            .iter()
                            .map(|document| {
                                Box::new(MetadataKey(document.clone()))
                                    as Box<dyn tough::key_source::KeySource>
                            })
                            .collect();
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
    let path = host.tree.environment().state_dir().join("config.json");
    std::fs::create_dir_all(path.parent().expect("a folder")).expect("a folder");
    let document = serde_json::json!({
        "level": 8,
        "updates": { "policy": "automatic", "source": source },
    });
    std::fs::write(&path, serde_json::to_vec(&document).expect("a document")).expect("written");
    #[cfg(unix)]
    std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600))
        .expect("a mode");
}
