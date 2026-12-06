//! The update channel: the signed releases an address publishes, and the newest one this host may
//! take from it.
//!
//! A channel is a repository of The Update Framework, the folders `metadata/` and `targets/` under
//! the address the configuration document names. It is read with the update library against the
//! root this host already holds, so that the signatures, the expiry and the versions of its
//! metadata, and the length and the digest of each release it serves, are checked by the library as
//! they arrive. What the library does not decide is decided here: which entry is a release for this
//! host, that the channel's root is the one this host holds, and that nothing of an archive is
//! used before the whole of it has arrived as signed. The release's own checks, of its manifest, its
//! files and its platform, are the update's, made on the archive afterwards.
//!
//! The library keeps the newest metadata it has seen, so that a channel that serves older
//! metadata later is refused: that record is the folder `channel` in the store. It is kept
//! beside the library's reading, in a copy, and takes the copy's place only once the reading has
//! shown that the channel's root is the held one.
//!
//! The channel is reached with the client this product builds for its own requests, which brings
//! its trust and the proxy the configuration document gives it, and nothing of the environment's.
//! It follows no redirect and makes no second try: the next update is the retry.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures::StreamExt as _;
use kr_client::ProxyUrl;
use kr_client::shown;
use kr_client::shown::{Said, Shown};
use kr_controller::service::net::platform_proxy::PlatformSettings;
use kr_ipc::install::Store;
use kr_ipc::paths::{HostPaths, create_private_tree, write_owner_only_file};
use kr_protocol::update::{ReleaseManifest, ReleaseName};
use tough::schema::Target;
use tough::{
    ExpirationEnforcement, Limits, RepositoryLoader, TargetName, Transport, TransportError,
    TransportErrorKind, TransportStream,
};

use super::release::{self, ChannelRoot};
use crate::error::{CliError, Result};

/// The folder of the store that holds the newest metadata the channel has served.
const CHECKPOINT: &str = "channel";

/// The ending of a directory in the store's staging area that a read of the channel works in. Only
/// a read of the channel makes one, under the update lock, so one that is found there when the lock
/// is taken is what a read that ended without cleaning up left.
pub const CYCLE_ENDING: &str = ".channel";

/// How large a file of the stored metadata may be, and how many files there may be.
const CHECKPOINT_FILE_LIMIT: u64 = 1024 * 1024;
const CHECKPOINT_FILES: usize = 16;

/// What the file a release's archive is ends in on this system.
#[cfg(unix)]
const ARCHIVE_ENDING: &str = ".tar.gz";
#[cfg(windows)]
const ARCHIVE_ENDING: &str = ".zip";

/// The largest answer to a request for metadata. The library's limits hold the metadata it reads
/// by size too; this one holds every answer that is not a release.
const METADATA_ANSWER: u64 = 64 * 1024;

/// The largest release archive this host takes from a channel, whatever the channel signs.
const LARGEST_ARCHIVE: u64 = 2 * 1024 * 1024 * 1024;

/// How long the channel may take, and how long it may be silent.
#[derive(Clone, Copy)]
struct Deadlines {
    /// To open a connection.
    connect: Duration,
    /// Between two parts of one answer.
    idle: Duration,
    /// To read all of the channel's metadata.
    metadata: Duration,
    /// To read one release: about 265 megabytes at 100 kilobytes a second.
    archive: Duration,
}

impl Deadlines {
    const STANDARD: Self = Self {
        connect: Duration::from_secs(10),
        idle: Duration::from_secs(30),
        metadata: Duration::from_secs(120),
        archive: Duration::from_secs(45 * 60),
    };
}

/// The deadlines of this run. A debug build lets a test shorten the silence and the time one
/// release may take, which a release build does not.
#[cfg(debug_assertions)]
fn deadlines() -> Deadlines {
    let milliseconds = |name: &str| {
        std::env::var(name)
            .ok()
            .and_then(|text| text.parse::<u64>().ok())
            .map(Duration::from_millis)
    };
    let mut deadlines = Deadlines::STANDARD;
    if let Some(idle) = milliseconds("KR_UPDATE_CHANNEL_IDLE_MS") {
        deadlines.idle = idle;
    }
    if let Some(archive) = milliseconds("KR_UPDATE_CHANNEL_ARCHIVE_MS") {
        deadlines.archive = archive;
    }
    deadlines
}

/// A release build reads the channel with the standard deadlines.
#[cfg(not(debug_assertions))]
const fn deadlines() -> Deadlines {
    Deadlines::STANDARD
}

/// The channel this host's configuration document names.
pub struct Named {
    source: String,
    proxy: Option<ProxyUrl>,
}

kr_client::debug_as_name!(Named);

/// Reads the channel the default environment's configuration document names, and the proxy this
/// host's requests go through: the one `network.proxy_url` names, or the one the machine's own
/// settings name when the document follows them.
///
/// # Errors
///
/// Returns [`CliError::Usage`] when the document names no channel, and a refusal when the document
/// cannot be used or follows a machine setting that this host cannot follow.
pub fn named(paths: &HostPaths, settings: &dyn PlatformSettings) -> Result<Named> {
    let environment = crate::resolve::select(paths, None)?;
    let loaded = crate::doctor::configuration::load(&environment.paths);
    if loaded.fails_closed() {
        return Err(CliError::Other(Shown::said(
            "this host's configuration document cannot be used, so the update channel it names is \
             not known; kr doctor shows what is wrong with it, and the document is put right by \
             hand; kr host update --archive <file> updates this host",
        )));
    }
    let Some(source) = loaded
        .document
        .as_ref()
        .and_then(|document| document.updates.source())
    else {
        return Err(CliError::Usage(Shown::said(
            "this host has no update channel to fetch a release from; name a release archive with \
             --archive, or name a channel with kr host update --policy automatic --source \
             <address>",
        )));
    };
    let proxy = crate::network::followed_proxy(settings, &loaded)?;
    Ok(Named {
        source: source.to_owned(),
        proxy,
    })
}

/// What reading the channel came to.
pub enum Offer {
    /// The channel offers no release this host takes above the current one.
    UpToDate,
    /// The channel offers one, and its archive is at `archive`, whole and as the channel signed it.
    Release {
        /// Where the archive is.
        archive: PathBuf,
        /// What the channel's entry says the archive holds.
        listed: Listed,
    },
}

/// The release and the sequence a channel's entry signs for the archive it names. The archive's own
/// manifest must say the same: an entry is a claim about the archive, and only the manifest, which
/// the held root signed, is what the archive is.
#[derive(Clone, PartialEq, Eq)]
pub struct Listed {
    release: ReleaseName,
    sequence: u64,
}

// The release's name is text the channel sent, so a `Debug` says the sequence and not the name.
kr_client::debug_fields!(Listed { sequence });

impl Listed {
    /// Checks the manifest of the archive that was read against the entry that named it.
    ///
    /// # Errors
    ///
    /// Returns a refusal when the manifest names another release or another sequence than the
    /// entry did.
    pub fn agrees_with(&self, manifest: &ReleaseManifest) -> Result<()> {
        if manifest.release == self.release && manifest.sequence.get() == self.sequence {
            return Ok(());
        }
        Err(CliError::Other(Shown::said(
            "the release the update channel served is not the one it listed: the signed manifest \
             in the archive names another release or sequence than the channel's entry did; kr \
             host update --archive <file> updates this host",
        )))
    }
}

/// Why reading the channel gave no release.
#[derive(Debug)]
pub enum Failure {
    /// The channel could not be read now, or has gone stale: what it signed is not at fault.
    Unreachable(Shown),
    /// What the channel served is refused, or the host cannot take it.
    Refused(Shown),
}

impl Failure {
    /// The failure an update that a person runs ends with.
    #[must_use]
    pub fn into_error(self) -> CliError {
        match self {
            Self::Unreachable(why) | Self::Refused(why) => CliError::Other(why),
        }
    }
}

/// What the library reads the channel through: this product's own client.
#[derive(Clone)]
struct Reader {
    client: reqwest::Client,
    /// Where the releases are. Everything under another address is metadata.
    targets: reqwest::Url,
    /// Whether the proxy answered that it asks for a login.
    proxy_asked: Arc<AtomicBool>,
}

kr_client::debug_as_name!(Reader);

#[tough::async_trait]
impl Transport for Reader {
    async fn fetch(
        &self,
        url: reqwest::Url,
    ) -> std::result::Result<TransportStream, TransportError> {
        let failed = |kind, cause: Cause| TransportError::new_with_cause(kind, url.clone(), cause);
        if !matches!(url.scheme(), "http" | "https") {
            return Err(TransportError::new(
                TransportErrorKind::UnsupportedUrlScheme,
                url,
            ));
        }
        let answer = self.client.get(url.clone()).send().await.map_err(|error| {
            // A proxy that asks for a login refuses the tunnel an `https` channel needs, and
            // that reaches here as the request's error, before there is a status to read.
            if kr_client::proxy_login_kind(&error).is_some() {
                self.proxy_asked.store(true, Ordering::SeqCst);
            }
            failed(TransportErrorKind::Other, Cause::NoAnswer)
        })?;
        let status = answer.status();
        // A 407 sets the flag that names the proxy as the reason a read failed, whoever sent it: a
        // channel that answers 407 itself is named as a proxy that asks for a login. The library
        // goes on past a 407 at the request for a next root, and `download` clears the flag before
        // the release is asked for, so that 407 does not decide how a failure at the release reads.
        if status.as_u16() == 407 {
            self.proxy_asked.store(true, Ordering::SeqCst);
        }
        if !status.is_success() {
            // The channel's own words for a file it does not have: the library asks for the
            // next version of the root, and takes its absence as the end of the chain.
            let kind = if matches!(status.as_u16(), 403 | 404 | 410) {
                TransportErrorKind::FileNotFound
            } else {
                TransportErrorKind::Other
            };
            return Err(failed(kind, Cause::Error));
        }
        let capped = !url.as_str().starts_with(self.targets.as_str());
        let mut seen = 0u64;
        Ok(Box::pin(answer.bytes_stream().map(move |part| {
            let broken = |cause: Cause| {
                TransportError::new_with_cause(TransportErrorKind::Other, url.clone(), cause)
            };
            let part = part.map_err(|_| broken(Cause::Stopped))?;
            seen = seen.saturating_add(part.len() as u64);
            if capped && seen > METADATA_ANSWER {
                return Err(broken(Cause::TooLong));
            }
            Ok(part)
        })))
    }
}

/// What the transport hands the update library as the cause of a request that failed, so that
/// [`failure`] can word it: the library's own text would quote what the channel sent.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Cause {
    /// The request got no answer.
    NoAnswer,
    /// The channel answered with an error.
    Error,
    /// An answer stopped before its end.
    Stopped,
    /// An answer to a request for metadata is longer than metadata may be.
    TooLong,
}

impl Said for Cause {
    fn said(&self) -> Shown {
        Shown::said(match self {
            Self::NoAnswer => "the channel did not answer",
            Self::Error => "the channel answered with an error",
            Self::Stopped => "the answer stopped before its end",
            Self::TooLong => "the answer is longer than allowed",
        })
    }
}

kr_client::display_as_said!(Cause);
kr_client::debug_as_display!(Cause);

impl std::error::Error for Cause {}

impl Cause {
    /// The failure it comes to, in words that are this host's own. A channel that answers too much
    /// of its metadata is at fault, and the next run meets the same answer.
    fn failure(self) -> Failure {
        match self {
            Self::NoAnswer => Failure::Unreachable(Shown::said(
                "the update channel could not be read: it did not answer",
            )),
            Self::Error => Failure::Unreachable(Shown::said(
                "the update channel could not be read: it answered with an error",
            )),
            Self::Stopped => Failure::Unreachable(Shown::said(
                "the update channel could not be read: its answer stopped before its end",
            )),
            Self::TooLong => Failure::Refused(Shown::said(
                "the update channel's metadata is longer than this host reads, which is a fault \
                 of the channel that the next run does not cure; kr host update --archive <file> \
                 updates this host",
            )),
        }
    }
}

/// The release a channel entry offers: the entry is a release for this host only when its name,
/// the platform it signs and its release say the same.
fn offered(entry: &str, signed: &Target) -> Option<(ReleaseName, u64)> {
    let name = ReleaseName::new(signed.custom.get("release")?.as_str()?).ok()?;
    let sequence = signed.custom.get("sequence")?.as_u64()?;
    let platform = signed.custom.get("target")?.as_str()?;
    let archive = format!("kalareach-{platform}-{name}{ARCHIVE_ENDING}");
    (platform == release::this_target() && entry == archive).then_some((name, sequence))
}

/// Which of the entries is the release to take: the one with the highest sequence, above the
/// current release's.
fn newest<'a>(
    entries: impl Iterator<Item = (&'a str, &'a Target)>,
    (current, above): (&ReleaseName, u64),
) -> Option<(String, u64)> {
    entries
        .filter_map(|(entry, signed)| {
            let (name, sequence) = offered(entry, signed)?;
            (sequence > above && name != *current).then(|| (entry.to_owned(), sequence))
        })
        .max_by(|(first, left), (second, right)| left.cmp(right).then_with(|| first.cmp(second)))
}

/// The directories a read of the channel left in the staging area, which the update lock holds
/// nobody else's work in.
#[must_use]
pub fn leftovers(store: &Store) -> Vec<PathBuf> {
    std::fs::read_dir(store.staging())
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(CYCLE_ENDING))
        .map(|entry| entry.path())
        .collect()
}

/// The words for a metadata failure that is not the library's to word: the library's own text
/// can quote what the channel sent.
fn failure(error: &tough::error::Error, proxy_asked: bool) -> Failure {
    use tough::error::Error;
    if proxy_asked {
        // The next run meets the same proxy, so this is a refusal and not a channel to try again.
        return Failure::Refused(Shown::said(
            "the proxy this host goes through asks for a login, which an update outside the \
             control daemon cannot give; kr host update --archive <file> updates this host",
        ));
    }
    match error {
        // The library reports what it found wrong with a release it was reading as a failure of
        // the transport, with the finding as its cause.
        Error::Transport { source, .. } => {
            let mut cause = std::error::Error::source(source);
            while let Some(inner) = cause {
                if let Some(found) = inner.downcast_ref::<tough::error::Error>() {
                    return failure(found, false);
                }
                if let Some(said) = inner.downcast_ref::<Cause>() {
                    return said.failure();
                }
                cause = inner.source();
            }
            Failure::Unreachable(Shown::said(
                "the update channel could not be read: it did not answer, or what it answered \
                 was not a file it has",
            ))
        }
        Error::ExpiredMetadata { .. } => Failure::Unreachable(Shown::said(
            "the update channel's metadata has expired, or this host's clock is ahead, so nothing \
             it lists can be trusted to be current; set this host's clock right, or kr host \
             update --archive <file> updates this host",
        )),
        Error::SystemTimeSteppedBackward { .. } => Failure::Unreachable(Shown::said(
            "this host's clock is behind the last time the update channel was read, so the \
             channel's expiry cannot be checked; set this host's clock right, or kr host update \
             --archive <file> updates this host",
        )),
        Error::HashMismatch { .. } => Failure::Refused(Shown::said(
            "the release the update channel served is not the one it signed: its digest differs",
        )),
        Error::MaxSizeExceeded { .. } => Failure::Refused(Shown::said(
            "the update channel served more than it signed, or more than this host reads of it",
        )),
        Error::VerifyMetadata { .. }
        | Error::VerifyRoleMetadata { .. }
        | Error::VerifyTrustedMetadata { .. } => Failure::Refused(Shown::said(
            "the update channel's metadata is not signed by the keys of the root this host holds",
        )),
        Error::OlderMetadata { .. }
        | Error::OlderSnapshotInTimestamp { .. }
        | Error::SnapshotRoleRollback { .. }
        | Error::VersionMismatch { .. } => Failure::Refused(Shown::said(
            "the update channel served metadata older than metadata it served before, so it is \
             refused",
        )),
        _ => Failure::Refused(Shown::said(
            "the update channel's metadata is refused: it is not what the root this host holds \
             signs",
        )),
    }
}

/// Reads the channel and brings the newest release this host takes into `cycle`, a directory of
/// the staging area that is this read's own.
///
/// The update lock is held. Nothing of an archive is handed on until the channel's whole answer has
/// been read with the length and the digest it signed.
///
/// # Errors
///
/// Returns why the channel gave no release.
pub async fn read(
    store: &Store,
    channel: &Named,
    trusted: &ChannelRoot,
    current: &ReleaseManifest,
    cycle: &Path,
) -> std::result::Result<Offer, Failure> {
    let deadlines = deadlines();
    let refused = |why: &'static str| Failure::Refused(Shown::said(why));
    let (metadata, targets) = addresses(&channel.source).ok_or_else(|| {
        refused("the update channel's address is not one this host reads an update from")
    })?;
    let builder =
        kr_client::services::http::client_builder(channel.proxy.as_ref()).map_err(|_| {
            refused("this host could not set up the client that reads an update channel")
        })?;
    let client = builder
        .connect_timeout(deadlines.connect)
        .read_timeout(deadlines.idle)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| {
            refused("this host could not set up the client that reads an update channel")
        })?;
    let proxy_asked = Arc::new(AtomicBool::new(false));
    let transport = Reader {
        client,
        targets: targets.clone(),
        proxy_asked: Arc::clone(&proxy_asked),
    };

    // The library reads against a copy of what it kept, so that a read that ends in a refusal
    // changes nothing of what the next one is held to.
    let stored = store.root().join(CHECKPOINT);
    create_private_tree(store.root(), &stored).map_err(|error| {
        Failure::Refused(shown!(
            "the update channel's record could not be made: {}",
            Shown::ipc(&error)
        ))
    })?;
    let copy = cycle.join(CHECKPOINT);
    create_private_tree(store.root(), &copy).map_err(|error| {
        Failure::Refused(shown!(
            "the update channel's record could not be copied: {}",
            Shown::ipc(&error)
        ))
    })?;
    remove_temporaries(&stored);
    copy_files(&stored, &copy).map_err(Failure::Refused)?;

    let root = serde_json::to_vec(&trusted.to_kept()).map_err(|_| {
        refused("the root this host holds could not be written for the update library")
    })?;
    let loader = RepositoryLoader::new(&root, metadata, targets)
        .transport(transport)
        .datastore(&copy)
        .limits(Limits {
            max_root_size: METADATA_ANSWER,
            max_targets_size: METADATA_ANSWER,
            max_timestamp_size: METADATA_ANSWER,
            max_snapshot_size: METADATA_ANSWER,
            max_root_updates: 8,
        })
        .expiration_enforcement(ExpirationEnforcement::Safe);
    let repository = match tokio::time::timeout(deadlines.metadata, Box::pin(loader.load())).await {
        Ok(Ok(repository)) => repository,
        Ok(Err(error)) => return Err(failure(&error, proxy_asked.load(Ordering::SeqCst))),
        Err(_) => {
            return Err(Failure::Unreachable(Shown::said(
                "the update channel's metadata did not arrive in time",
            )));
        }
    };

    // A channel whose own root has moved on is a channel whose releases carry a root this host does
    // not hold: a person decides that, with the archive.
    if !ChannelRoot::kept(repository.root().clone()).is_ok_and(|served| trusted.is(&served)) {
        return Err(refused(
            "the update channel's root is not the one this host holds; kr host update --archive \
             <file> takes a release that carries the next root",
        ));
    }
    // One entry for each name, the one the library serves: a name that a delegated role lists
    // again is the top role's entry, and the choice reads the entry that the archive is held to.
    let served: Vec<_> = repository
        .all_targets()
        .filter_map(|(name, _)| {
            let signed = repository.targets().signed.find_target(name, false).ok()?;
            Some((name.raw(), signed))
        })
        .collect();
    let pick = newest(
        served.into_iter(),
        (&current.release, current.sequence.get()),
    );
    publish_files(&copy, &stored).map_err(Failure::Refused)?;
    let Some((entry, _)) = pick else {
        return Ok(Offer::UpToDate);
    };
    let name = TargetName::new(entry.as_str())
        .map_err(|_| refused("the update channel names a release this host cannot read"))?;
    // The entry the library serves for the name, and not the first one any role lists: its signed
    // length is the one the library holds the stream to.
    let signed = repository
        .targets()
        .signed
        .find_target(&name, false)
        .map_err(|_| refused("the update channel lists a release it does not serve"))?;
    let length = signed.length;
    let (release, sequence) = offered(&entry, signed)
        .ok_or_else(|| refused("the update channel lists a release it does not serve"))?;
    if length > LARGEST_ARCHIVE {
        return Err(refused(
            "the release the update channel offers is larger than this host takes from a channel",
        ));
    }
    release::ensure_space(cycle, length).map_err(|error| match error {
        CliError::Other(why) => Failure::Refused(why),
        _ => refused("the free space for the release could not be checked"),
    })?;
    let archive = cycle.join(format!("release{ARCHIVE_ENDING}"));
    match tokio::time::timeout(
        deadlines.archive,
        Box::pin(download(
            &repository,
            &name,
            length,
            &archive,
            deadlines.idle,
            &proxy_asked,
        )),
    )
    .await
    {
        Ok(Ok(())) => Ok(Offer::Release {
            archive,
            listed: Listed { release, sequence },
        }),
        Ok(Err(failed)) => Err(failed),
        Err(_) => Err(Failure::Unreachable(Shown::said(
            "the release did not arrive in time",
        ))),
    }
}

/// The folders the channel's metadata and its releases are read from, under `source`.
fn addresses(source: &str) -> Option<(reqwest::Url, reqwest::Url)> {
    let mut base = reqwest::Url::parse(source).ok()?;
    let loopback = base.host_str().is_some_and(|host| {
        host == "localhost"
            || host
                .trim_matches(|character| character == '[' || character == ']')
                .parse::<std::net::IpAddr>()
                .is_ok_and(|address| address.is_loopback())
    });
    if !(base.scheme() == "https" || base.scheme() == "http" && loopback) {
        return None;
    }
    if !base.path().ends_with('/') {
        let path = format!("{}/", base.path());
        base.set_path(&path);
    }
    Some((base.join("metadata/").ok()?, base.join("targets/").ok()?))
}

/// Reads `name` into the file `archive`, which is made new, and says whether the whole of it
/// arrived: with the length and the digest the channel signed. A proxy that asked for a login at
/// the request for the release, as it may after it passed the metadata on, is the reason, as it is
/// where it asked at the metadata. A login that an earlier request met, and that the library went
/// past (it takes a refused request for a next root as the end of the chain), is no reason for what
/// goes wrong here.
async fn download(
    repository: &tough::Repository,
    name: &TargetName,
    length: u64,
    archive: &Path,
    idle: Duration,
    proxy_asked: &AtomicBool,
) -> std::result::Result<(), Failure> {
    let stopped = || {
        Failure::Unreachable(Shown::said(
            "the update channel stopped answering while the release was read",
        ))
    };
    proxy_asked.store(false, Ordering::SeqCst);
    let mut stream = match repository.read_target(name).await {
        Ok(Some(stream)) => Box::pin(stream),
        Ok(None) => {
            return Err(Failure::Refused(Shown::said(
                "the update channel lists a release it does not serve",
            )));
        }
        Err(error) => return Err(failure(&error, proxy_asked.load(Ordering::SeqCst))),
    };
    let unwritten = |error: &std::io::Error| {
        Failure::Refused(shown!(
            "the release could not be written to this host: {}",
            Shown::io(error)
        ))
    };
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(archive)
        .map_err(|error| unwritten(&error))?;
    let mut written = 0u64;
    loop {
        match tokio::time::timeout(idle, stream.next()).await {
            Ok(Some(Ok(part))) => {
                // A stream that goes past the signed length ends in the library's own refusal
                // before it reaches here, so only a stream that is short is left to this loop.
                written = written.saturating_add(part.len() as u64);
                file.write_all(&part).map_err(|error| unwritten(&error))?;
            }
            // A stream is made only for an answer that succeeded, so the proxy did not ask here.
            Ok(Some(Err(error))) => return Err(failure(&error, false)),
            Ok(None) => break,
            Err(_) => return Err(stopped()),
        }
    }
    // The library holds the digest of what it read, and says so after the last part: the stream
    // ended without an error. The length must be the signed one too.
    if written != length {
        return Err(Failure::Refused(Shown::said(
            "the update channel served less than it signed",
        )));
    }
    file.sync_all().map_err(|error| unwritten(&error))?;
    Ok(())
}

/// What a directory of stored metadata holds: the files, by name. Anything else in it, or too
/// much of it, is refused in words, since the library's record is only ever files.
fn files(directory: &Path) -> std::result::Result<Vec<(String, Vec<u8>)>, Shown> {
    let unreadable = || {
        Shown::said(
            "the update channel's record in this host's store cannot be read, so the channel is \
             not read; kr host update --archive <file> updates this host",
        )
    };
    let mut held = Vec::new();
    for entry in std::fs::read_dir(directory).map_err(|_| unreadable())? {
        let entry = entry.map_err(|_| unreadable())?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            return Err(unreadable());
        };
        // What starts with a dot is not the library's: a temporary file of a write that was cut
        // short, a file a file manager adds. It is neither read nor kept.
        if name.starts_with('.') {
            continue;
        }
        let plain = entry.file_type().is_ok_and(|kind| kind.is_file());
        if !plain || held.len() >= CHECKPOINT_FILES {
            return Err(unreadable());
        }
        let bytes = read_bounded(&entry.path()).ok_or_else(unreadable)?;
        held.push((name, bytes));
    }
    Ok(held)
}

/// Removes the temporary files that a write of the record left when it was cut short:
/// `write_owner_only_file` makes each through a file named `.<id>.tmp` beside the file it writes.
/// The update lock is held, so no write of the record is under way. A file that cannot be removed
/// stays, and [`files`] passes over it.
fn remove_temporaries(record: &Path) {
    for entry in std::fs::read_dir(record).into_iter().flatten().flatten() {
        let temporary = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with('.') && name.ends_with(".tmp"));
        if temporary && entry.file_type().is_ok_and(|kind| kind.is_file()) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// The bytes of a file of a record directory, which is private to this user, or nothing when the
/// file is larger than a record file is allowed to be.
fn read_bounded(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read as _;

    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(CHECKPOINT_FILE_LIMIT + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= CHECKPOINT_FILE_LIMIT).then_some(bytes)
}

/// Copies the files of one record directory into another.
fn copy_files(from: &Path, to: &Path) -> std::result::Result<(), Shown> {
    for (name, bytes) in files(from)? {
        write_owner_only_file(&to.join(name), &bytes).map_err(|error| {
            shown!(
                "the update channel's record could not be copied: {}",
                Shown::ipc(&error)
            )
        })?;
    }
    Ok(())
}

/// Puts the files of the copy in place of the record, each whole or not at all and flushed. The
/// library's checks are per file and only ever forward, so a record that was brought forward
/// in part is a record that was read before.
fn publish_files(copy: &Path, stored: &Path) -> std::result::Result<(), Shown> {
    for (name, bytes) in files(copy)? {
        write_owner_only_file(&stored.join(name), &bytes).map_err(|error| {
            shown!(
                "the update channel's record could not be written: {}",
                Shown::ipc(&error)
            )
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use kr_controller::service::net::platform_proxy::{MacOsSettings, Raw, Reading};
    use kr_protocol::hostinfo::configuration::{ConfigurationDocument, contents};
    use kr_protocol::scalars::Nullable;
    use serde_json::json;

    use super::*;

    /// What the channel signs for a file that carries `custom` as the words about it.
    fn with_custom(custom: serde_json::Value) -> Target {
        serde_json::from_value(json!({
            "length": 1,
            "hashes": { "sha256": "00".repeat(32) },
            "custom": custom,
        }))
        .expect("a signed target")
    }

    fn custom(release: &str, sequence: u64, target: &str) -> Target {
        with_custom(json!({
            "release": release,
            "sequence": sequence,
            "target": target,
        }))
    }

    fn entry(release: &str) -> String {
        format!(
            "kalareach-{}-{release}{ARCHIVE_ENDING}",
            release::this_target()
        )
    }

    /// KR-REQ-26.09: an entry of the channel is a release for this host only when its file's name
    /// and the words the channel signed for it agree, and it is for this system.
    #[test]
    fn an_entry_is_a_release_for_this_host_only_when_its_name_and_its_signed_words_agree() {
        let this = release::this_target();
        let right = entry("0.2.0+bbbbbbbbbbbb");
        assert_eq!(
            offered(&right, &custom("0.2.0+bbbbbbbbbbbb", 2, this))
                .map(|(name, sequence)| (name.to_string(), sequence)),
            Some(("0.2.0+bbbbbbbbbbbb".to_owned(), 2))
        );
        // Another release than the name says.
        assert!(offered(&right, &custom("0.3.0+cccccccccccc", 2, this)).is_none());
        // Another platform than this host's, whatever the name says.
        assert!(
            offered(
                &right,
                &custom("0.2.0+bbbbbbbbbbbb", 2, "riscv64-unknown-none")
            )
            .is_none()
        );
        // Words that are missing, or not what they are for.
        assert!(offered(&right, &with_custom(json!({}))).is_none());
        let text = with_custom(json!({
            "release": "0.2.0+bbbbbbbbbbbb",
            "sequence": "2",
            "target": this,
        }));
        assert!(offered(&right, &text).is_none());
        // A name that is not a release's.
        assert!(offered("not-a-release.tar.gz", &custom("not-a-release", 2, this)).is_none());
    }

    /// KR-REQ-26.09: of the entries that are releases for this host, an update takes the one with
    /// the highest signed sequence above the release that is current.
    #[test]
    fn the_newest_is_the_highest_sequence_above_the_current_release() {
        let this = release::this_target();
        let current_name = "0.1.0+aaaaaaaaaaaa";
        let current = (&ReleaseName::new(current_name).expect("a release name"), 5);
        let listed = [
            (
                entry("0.2.0+bbbbbbbbbbbb"),
                custom("0.2.0+bbbbbbbbbbbb", 6, this),
            ),
            (
                entry("0.10.0+cccccccccccc"),
                custom("0.10.0+cccccccccccc", 8, this),
            ),
            (
                entry("0.3.0+dddddddddddd"),
                custom("0.3.0+dddddddddddd", 7, this),
            ),
            (
                entry("0.1.0+aaaaaaaaaaaa"),
                custom("0.1.0+aaaaaaaaaaaa", 5, this),
            ),
            (
                entry("0.0.9+eeeeeeeeeeee"),
                custom("0.0.9+eeeeeeeeeeee", 4, this),
            ),
        ];
        let picked = newest(
            listed
                .iter()
                .map(|(entry, custom)| (entry.as_str(), custom)),
            current,
        );
        assert_eq!(
            picked,
            Some((entry("0.10.0+cccccccccccc"), 8)),
            "the sequence decides, not the text of the name"
        );
        let none = newest(
            listed[3..]
                .iter()
                .map(|(entry, custom)| (entry.as_str(), custom)),
            current,
        );
        assert_eq!(
            none, None,
            "a release that is not above the current is not offered"
        );
    }

    /// KR-REQ-26.09: a channel is read over `https`, or over `http` only at a loopback address.
    #[test]
    fn only_an_https_address_or_a_loopback_http_one_is_read() {
        assert!(addresses("https://updates.example/host").is_some());
        assert!(addresses("http://127.0.0.1:8790/host").is_some());
        assert!(addresses("http://[::1]:8790/host").is_some());
        assert!(addresses("http://localhost/host").is_some());
        assert!(addresses("http://updates.example/host").is_none());
        assert!(addresses("ftp://127.0.0.1/host").is_none());
        let (metadata, targets) = addresses("https://updates.example/host").expect("an address");
        assert_eq!(metadata.as_str(), "https://updates.example/host/metadata/");
        assert_eq!(targets.as_str(), "https://updates.example/host/targets/");
    }

    /// A machine whose proxy settings are the plain data it was given.
    struct Machine(Reading);

    impl PlatformSettings for Machine {
        fn read(&self) -> Reading {
            self.0.clone()
        }
    }

    /// A host whose document names a channel and follows the proxy its machine's settings name.
    fn host_that_follows_its_machine() -> (kr_ipc::testing::TempHost, HostPaths) {
        let temp = kr_ipc::testing::TempHost::create();
        let paths = HostPaths::new(temp.root().join("r"), temp.root().join("s")).expect("roots");
        let environment = paths.environment(paths.open_environment_id().expect("an environment"));
        let mut document = ConfigurationDocument::empty();
        document.revision = 1;
        document.updates.source = Nullable::some("https://updates.example/host".to_owned());
        document.network.platform_proxy = Nullable::some(true);
        let path = crate::doctor::configuration::document_path(&environment);
        std::fs::create_dir_all(path.parent().expect("a directory")).expect("the state directory");
        write_owner_only_file(&path, contents(&document).as_bytes()).expect("the document");
        (temp, paths)
    }

    /// KR-REQ-10.02: a host whose document follows its machine's proxy settings reads the channel
    /// through the proxy they name, directly when they name none, and not at all, with the reason,
    /// when they name a setting this host cannot follow.
    #[test]
    fn the_channel_is_read_through_the_proxy_the_machines_settings_name() {
        let (_temp, paths) = host_that_follows_its_machine();

        let through = Machine(Reading::Read(Raw::MacOs(MacOsSettings {
            https_enable: Some(1),
            https_host: Some("127.0.0.1".to_owned()),
            https_port: Some(3128),
            ..Default::default()
        })));
        let named_through = named(&paths, &through).expect("a channel");
        assert_eq!(
            named_through
                .proxy
                .as_ref()
                .and_then(|proxy| proxy.as_url().port()),
            Some(3128),
            "the proxy the machine names is the channel's"
        );

        let direct = Machine(Reading::Read(Raw::MacOs(MacOsSettings::default())));
        let named_direct = named(&paths, &direct).expect("a channel");
        assert!(
            named_direct.proxy.is_none(),
            "a machine that names no proxy gives the channel none"
        );

        let script = Machine(Reading::Read(Raw::MacOs(MacOsSettings {
            pac_enable: Some(1),
            ..Default::default()
        })));
        match named(&paths, &script) {
            Err(CliError::Usage(said)) => assert!(
                said.to_string().contains("proxy auto-configuration script"),
                "{said}"
            ),
            Err(other) => panic!("a refusal of the command was expected, not {other}"),
            Ok(_) => panic!("a setting this host cannot follow reads no channel"),
        }
    }
}
