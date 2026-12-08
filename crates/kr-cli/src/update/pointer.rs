//! The update pointer: the one small file that a tester release publishes, and the archive that it
//! names.
//!
//! A build that a tester cut makes holds the address of the pointer, and every other build holds
//! none and reads nothing. The pointer says which release is the newest, with the address, the
//! length and the SHA-256 of the archive for each target. It is a hint that no signature covers: it
//! can hide a newer release, and it cannot make this host take code that the release keys did not
//! sign. The archive that it names goes through the same steps as one named with `--archive`, which
//! check the signed manifest against the root this host holds, and only then is the manifest held to
//! what the pointer said: the release, the sequence and the target.
//!
//! The reader is strict and bounded: a file that is too long, a member it does not know, a release
//! name that is not one, a length over the largest archive and an archive address that is not the
//! one the release makes under the fixed base are refused.
//!
//! The archive is a new download: `https` only, from the fixed base, with exactly one redirect, to
//! any `https` host, and the length of the pointer is the length of the archive. A longer archive
//! is cut where it passes the length and refused, and nothing of it is unpacked.

use std::io::Write as _;
use std::path::Path;
use std::time::Duration;

use futures::StreamExt as _;
use kr_client::ProxyUrl;
use kr_client::shown::Shown;
use kr_controller::service::net::platform_proxy::PlatformSettings;
use kr_ipc::install::{Store, StoreLock};
use kr_ipc::paths::HostPaths;
use kr_protocol::update::{ReleaseManifest, ReleaseName};
use serde::Deserialize;
use sha2::{Digest as _, Sha256};

use super::release::{self, ChannelRoot};
use super::{AutomaticHold, Record, Staged};
use crate::error::{CliError, Result};

/// The address of the pointer, which only a build that a tester cut holds: the cut sets
/// `KR_TESTER_POINTER_ADDRESS` in its build environment.
const BUILT_IN_ADDRESS: Option<&str> = option_env!("KR_TESTER_POINTER_ADDRESS");

/// The fixed base that the address of every archive is made under.
const ARCHIVE_BASE: &str = "https://github.com/kalapowered/kalareach/releases/download";

/// The request header that says who asks. It names no version.
const USER_AGENT: &str = "kalareach-update";

/// The longest pointer, in bytes.
const LARGEST_POINTER: usize = 64 * 1024;

/// The largest archive that the pointer may name. The channel's own limit is twice this.
const LARGEST_ARCHIVE: u64 = 1 << 30;

/// The targets a pointer has an entry for, in the order it lists them.
const TARGETS: [&str; 4] = [
    "aarch64-apple-darwin",
    "x86_64-apple-darwin",
    "aarch64-unknown-linux-gnu",
    "x86_64-unknown-linux-gnu",
];

/// The name of the file an archive is written to, in the update's working folder.
const ARCHIVE_FILE: &str = "release.tar.gz";

/// How long the pointer and its archive may take, and how long either may be silent.
#[derive(Clone, Copy)]
struct Deadlines {
    /// To open a connection.
    connect: Duration,
    /// Between two parts of one answer.
    idle: Duration,
    /// To read the pointer.
    pointer: Duration,
    /// To read one archive: about 265 megabytes at 100 kilobytes a second.
    archive: Duration,
}

impl Deadlines {
    const STANDARD: Self = Self {
        connect: Duration::from_secs(10),
        idle: Duration::from_secs(30),
        pointer: Duration::from_secs(120),
        archive: Duration::from_secs(45 * 60),
    };
}

/// The deadlines of this run. A debug build lets a test shorten the silence and the time one archive
/// may take, with the variables that shorten the channel's, which a release build does not.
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

/// A release build reads with the standard deadlines.
#[cfg(not(debug_assertions))]
const fn deadlines() -> Deadlines {
    Deadlines::STANDARD
}

/// Why the pointer or its archive was refused, in words that quote nothing the server sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Refused(&'static str);

impl Refused {
    /// The failure that a command ends with.
    fn error(self) -> CliError {
        CliError::Other(Shown::said(self.0))
    }
}

const NOT_REACHED: Refused = Refused("the update pointer could not be reached");
const NOT_ANSWERED: Refused = Refused("the update pointer answered with an error");
const TOO_LONG: Refused = Refused("the update pointer is longer than this host reads");
const NOT_A_POINTER: Refused = Refused(
    "the update pointer is not in the form this host reads: it has a member, a release name, a \
     number or an address that this host does not accept",
);
const OUTSIDE_THE_BASE: Refused = Refused(
    "the update pointer names an archive at an address that is not the one its release has under \
     the fixed base",
);
const NO_CLIENT: Refused =
    Refused("this host could not set up the client that reads the update pointer");

/// Where the pointer is read and where the archives it names are said to be.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Locations {
    pointer: reqwest::Url,
    base: String,
}

kr_client::debug_as_name!(Locations);

impl Locations {
    /// Takes `address` and `base` as the places to read from: `https`, with no user information,
    /// query or fragment, or `http` on a loopback host where `plain_loopback` allows it.
    pub(crate) fn new(address: &str, base: &str, plain_loopback: bool) -> Option<Self> {
        let pointer = reqwest::Url::parse(address).ok()?;
        let archives = reqwest::Url::parse(base).ok()?;
        if !(is_place(&pointer, plain_loopback) && is_place(&archives, plain_loopback)) {
            return None;
        }
        Some(Self {
            pointer,
            base: base.trim_end_matches('/').to_owned(),
        })
    }

    /// The one address the archive of `release` for `target` has under the fixed base.
    pub(crate) fn archive_address(&self, target: &str, release: &ReleaseName) -> String {
        let tag = release.as_str().replace('+', "%2B");
        format!("{}/host/v{tag}/kalareach-{target}-{tag}.tar.gz", self.base)
    }
}

/// Whether the host of `url` is this machine.
fn is_loopback(url: &reqwest::Url) -> bool {
    url.host_str().is_some_and(|host| {
        host == "localhost"
            || host
                .trim_matches(|character| character == '[' || character == ']')
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    })
}

/// Whether `url` is a place that is read from: `https`, or `http` on a loopback host where
/// `plain_loopback` allows it, with a host and no user information, query or fragment. The pointer's
/// address and the base of the archives are held to this one rule.
fn is_place(url: &reqwest::Url, plain_loopback: bool) -> bool {
    let scheme_allowed =
        url.scheme() == "https" || (plain_loopback && is_loopback(url) && url.scheme() == "http");
    let bare = url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none();
    scheme_allowed && bare && url.host_str().is_some()
}

/// The places this build reads from, or none: a build that holds no address of the pointer reads
/// nothing. A debug build takes the places a test names in `KR_UPDATE_POINTER_ADDRESS` and
/// `KR_UPDATE_POINTER_BASE` before the address it was built with.
#[cfg(debug_assertions)]
pub(crate) fn locations() -> Option<Locations> {
    match std::env::var("KR_UPDATE_POINTER_ADDRESS") {
        Ok(address) => {
            let base =
                std::env::var("KR_UPDATE_POINTER_BASE").unwrap_or_else(|_| ARCHIVE_BASE.to_owned());
            Locations::new(&address, &base, true)
        }
        Err(_) => Locations::new(BUILT_IN_ADDRESS?, ARCHIVE_BASE, false),
    }
}

/// The places this build reads from, or none: a build that holds no address of the pointer reads
/// nothing.
#[cfg(not(debug_assertions))]
pub(crate) fn locations() -> Option<Locations> {
    Locations::new(BUILT_IN_ADDRESS?, ARCHIVE_BASE, false)
}

/// One archive that the pointer names.
#[derive(Clone, PartialEq, Eq)]
struct Entry {
    url: reqwest::Url,
    length: u64,
    sha256: [u8; 32],
}

kr_client::debug_as_name!(Entry);

/// A pointer that passed the reader: the newest release, and the archive of each target.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Pointer {
    release: ReleaseName,
    sequence: u64,
    entries: Vec<(String, Entry)>,
}

kr_client::debug_as_name!(Pointer);

impl Pointer {
    /// The release the pointer names.
    pub(crate) fn release(&self) -> &ReleaseName {
        &self.release
    }

    /// The sequence the pointer names.
    pub(crate) fn sequence(&self) -> u64 {
        self.sequence
    }

    /// The entry of `target`.
    fn entry(&self, target: &str) -> Option<&Entry> {
        self.entries
            .iter()
            .find(|(named, _)| named == target)
            .map(|(_, entry)| entry)
    }

    /// Reads a pointer, and refuses what is outside its shape and its bounds.
    pub(crate) fn parse(bytes: &[u8], locations: &Locations) -> std::result::Result<Self, Refused> {
        if bytes.len() > LARGEST_POINTER {
            return Err(TOO_LONG);
        }
        let document: Document = serde_json::from_slice(bytes).map_err(|_| NOT_A_POINTER)?;
        if document.schema != 1 || document.sequence >= 1_000_000_000_000_000_000 {
            return Err(NOT_A_POINTER);
        }
        let mut entries = Vec::with_capacity(TARGETS.len());
        for (target, listed) in document.targets.0 {
            let url = reqwest::Url::parse(&listed.url).map_err(|_| NOT_A_POINTER)?;
            if listed.url != locations.archive_address(&target, &document.release) {
                return Err(OUTSIDE_THE_BASE);
            }
            if !(1..=LARGEST_ARCHIVE).contains(&listed.length) {
                return Err(NOT_A_POINTER);
            }
            let sha256 = digest_of(&listed.sha256).ok_or(NOT_A_POINTER)?;
            entries.push((
                target,
                Entry {
                    url,
                    length: listed.length,
                    sha256,
                },
            ));
        }
        Ok(Self {
            release: document.release,
            sequence: document.sequence,
            entries,
        })
    }
}

/// 64 lower-case hexadecimal digits, as bytes.
fn digest_of(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64
        || !text
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    let mut bytes = [0u8; 32];
    for (place, pair) in bytes.iter_mut().zip(text.as_bytes().chunks(2)) {
        *place = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(bytes)
}

/// The pointer as the file states it. Any other member is refused.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    schema: u64,
    release: ReleaseName,
    sequence: u64,
    targets: Targets,
}

/// One archive as the file states it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Listed {
    url: String,
    length: u64,
    sha256: String,
}

/// The archives of the file: each of the four targets once, in the order the file lists them.
struct Targets(Vec<(String, Listed)>);

impl<'de> Deserialize<'de> for Targets {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        struct Reading;

        impl<'de> serde::de::Visitor<'de> for Reading {
            type Value = Targets;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("an entry for each target")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Targets, A::Error> {
                let mut entries: Vec<(String, Listed)> = Vec::with_capacity(TARGETS.len());
                while let Some((target, listed)) = map.next_entry::<String, Listed>()? {
                    // The next target in the order, and no other name, so that none is read twice.
                    if TARGETS.get(entries.len()) != Some(&target.as_str()) {
                        return Err(serde::de::Error::custom("a target out of its place"));
                    }
                    entries.push((target, listed));
                }
                if entries.len() != TARGETS.len() {
                    return Err(serde::de::Error::custom("a target is missing"));
                }
                Ok(Targets(entries))
            }
        }

        deserializer.deserialize_map(Reading)
    }
}

/// Builds the client that reads the pointer or an archive.
fn client(
    proxy: Option<&ProxyUrl>,
    (connect, idle): (Duration, Duration),
    redirects: reqwest::redirect::Policy,
) -> std::result::Result<reqwest::Client, Refused> {
    kr_client::services::http::client_builder(proxy)
        .map_err(|_| NO_CLIENT)?
        .user_agent(USER_AGENT)
        .connect_timeout(connect)
        .read_timeout(idle)
        .redirect(redirects)
        .build()
        .map_err(|_| NO_CLIENT)
}

/// The client that reads the pointer. A pointer is read where its address is: no redirect.
pub(crate) fn pointer_client(
    proxy: Option<&ProxyUrl>,
    limits: (Duration, Duration),
) -> std::result::Result<reqwest::Client, Refused> {
    client(proxy, limits, reqwest::redirect::Policy::none())
}

/// Reads the pointer from where `locations` says, and holds it to its shape and its bounds.
pub(crate) async fn fetch(
    client: &reqwest::Client,
    locations: &Locations,
) -> std::result::Result<Pointer, Refused> {
    let answer = client
        .get(locations.pointer.clone())
        .send()
        .await
        .map_err(|_| NOT_REACHED)?;
    if !answer.status().is_success() {
        return Err(NOT_ANSWERED);
    }
    let mut body: Vec<u8> = Vec::new();
    let mut stream = answer.bytes_stream();
    while let Some(part) = stream.next().await {
        let part = part.map_err(|_| NOT_REACHED)?;
        if body.len().saturating_add(part.len()) > LARGEST_POINTER {
            return Err(TOO_LONG);
        }
        body.extend_from_slice(&part);
    }
    Pointer::parse(&body, locations)
}

/// Whether an archive's download follows a redirect: the first one, when it goes to an `https`
/// address. `requested` is how many addresses the download has asked, the first included.
/// `plain_loopback` is false in every program that reads an archive; only a case that has no
/// certificate that the platform trusts sets it, so that it can show a second redirect refused
/// after a first one that went to a loopback address.
fn follows(requested: usize, next: &reqwest::Url, plain_loopback: bool) -> bool {
    requested == 1
        && (next.scheme() == "https"
            || (plain_loopback && next.scheme() == "http" && is_loopback(next)))
}

/// The client that reads an archive: it follows exactly one redirect, to any `https` host. The
/// pointer's SHA-256 and the signed manifest vouch for the bytes, not the host that serves them.
fn archive_client(
    proxy: Option<&ProxyUrl>,
    limits: (Duration, Duration),
) -> std::result::Result<reqwest::Client, Refused> {
    archive_client_with(proxy, limits, false)
}

/// [`archive_client`], where `plain_loopback` is what [`follows`] says it is.
fn archive_client_with(
    proxy: Option<&ProxyUrl>,
    limits: (Duration, Duration),
    plain_loopback: bool,
) -> std::result::Result<reqwest::Client, Refused> {
    client(
        proxy,
        limits,
        reqwest::redirect::Policy::custom(move |attempt| {
            if follows(attempt.previous().len(), attempt.url(), plain_loopback) {
                attempt.follow()
            } else {
                attempt.error("a redirect that this host does not follow")
            }
        }),
    )
}

/// What the pointer's entry says an archive is, and what its manifest must say too.
pub(super) struct Expected {
    release: ReleaseName,
    sequence: u64,
    target: &'static str,
}

impl Expected {
    /// Whether a manifest that names `release`, `sequence` and `target` is the one that the pointer
    /// named.
    fn agrees(&self, release: &ReleaseName, sequence: u64, target: &str) -> bool {
        *release == self.release && sequence == self.sequence && target == self.target
    }

    /// Holds the manifest of the archive that was read to the entry that named it.
    pub(super) fn agrees_with(&self, manifest: &ReleaseManifest) -> Result<()> {
        if self.agrees(&manifest.release, manifest.sequence.get(), &manifest.target) {
            return Ok(());
        }
        Err(CliError::Other(Shown::said(
            "the release that the update pointer named is not the one in the archive: the signed \
             manifest names another release, sequence or target than the pointer did; kr host \
             update --archive <file> updates this host",
        )))
    }
}

/// Writes the archive that `entry` names to `destination`, which is made new, and says whether the
/// whole of it arrived, as long as the pointer says and with its SHA-256. A longer archive is cut
/// where it passes the length: nothing past the length is written or read on.
async fn download(
    client: &reqwest::Client,
    entry: &Entry,
    destination: &Path,
    idle: Duration,
) -> std::result::Result<(), Refused> {
    let answer = client
        .get(entry.url.clone())
        .send()
        .await
        .map_err(|_| Refused("the update archive could not be reached"))?;
    if !answer.status().is_success() {
        return Err(Refused(
            "the update archive could not be had: the server answered with an error",
        ));
    }
    let unwritten =
        |_: std::io::Error| Refused("the update archive could not be written to this host");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)
        .map_err(unwritten)?;
    let mut hasher = Sha256::new();
    let mut written = 0u64;
    let mut stream = answer.bytes_stream();
    loop {
        let part = match tokio::time::timeout(idle, stream.next()).await {
            Ok(Some(Ok(part))) => part,
            Ok(Some(Err(_))) => return Err(Refused("the update archive stopped arriving")),
            Ok(None) => break,
            Err(_) => return Err(Refused("the update archive stopped arriving")),
        };
        if (part.len() as u64) > entry.length.saturating_sub(written) {
            return Err(Refused(
                "the update archive is longer than the pointer says",
            ));
        }
        hasher.update(&part);
        file.write_all(&part).map_err(unwritten)?;
        written += part.len() as u64;
    }
    if written < entry.length {
        return Err(Refused(
            "the update archive is shorter than the pointer says",
        ));
    }
    let digest: [u8; 32] = hasher.finalize().into();
    if digest != entry.sha256 {
        return Err(Refused(
            "the update archive is not the one the pointer names: its SHA-256 differs",
        ));
    }
    file.sync_all().map_err(unwritten)
}

/// The pointer as the host that runs `kr host update` takes it: where to read, and through which
/// proxy.
pub(super) struct Chosen {
    locations: Locations,
    proxy: Option<ProxyUrl>,
}

/// Whether `kr host update` reads the pointer: when the build holds the address of one and this
/// host's configuration document names no update channel. The configuration document is read only
/// then.
///
/// # Errors
///
/// Returns the refusal of a proxy setting that this host cannot follow.
pub(super) fn chosen(paths: &HostPaths, settings: &dyn PlatformSettings) -> Result<Option<Chosen>> {
    let Some(locations) = locations() else {
        return Ok(None);
    };
    let environment = crate::resolve::select(paths, None)?;
    let loaded = crate::doctor::configuration::load(&environment.paths);
    if !takes_the_pointer(&loaded) {
        return Ok(None);
    }
    let proxy = crate::network::followed_proxy(settings, &loaded)?;
    Ok(Some(Chosen { locations, proxy }))
}

/// Whether a host with this configuration takes its release from the pointer when `kr host update`
/// has no archive: the document can be used, and names no update channel. A document that cannot be
/// used is the channel's to name, in its own words. The notice's line is held to the same gate.
pub(crate) fn takes_the_pointer(loaded: &kr_protocol::hostinfo::configuration::Loaded) -> bool {
    !(loaded.fails_closed()
        || loaded
            .document
            .as_ref()
            .is_some_and(|document| document.updates.source().is_some()))
}

/// Where this host stands against a release that the pointer names.
#[derive(Clone)]
pub(crate) struct Standing {
    /// The sequence of the release this program runs as.
    pub(crate) running: u64,
    /// The sequence of the release this host rolled back from, when its last switch was a rollback.
    pub(crate) rolled_back_from: Option<u64>,
    /// The target this host runs on.
    pub(crate) target: &'static str,
}

impl Standing {
    /// Where this host stands, when it runs as a release of a store whose record can be read.
    pub(crate) fn of_this_host() -> Option<Self> {
        let (store, release) = super::this_release_store().ok()?;
        let manifest = super::installed_manifest(&store, &release).ok()?;
        let record = Record::read(&store).ok()?;
        let rolled_back_from = super::rolled_back_from(&store, &record, &manifest).ok()?;
        Some(Self {
            running: manifest.sequence.get(),
            rolled_back_from,
            target: release::this_target(),
        })
    }

    /// Whether the pointer has an archive for this host's target.
    pub(crate) fn has_an_archive(&self) -> bool {
        TARGETS.contains(&self.target)
    }

    /// Whether the daily notice says that a release of `sequence` is out: the pointer has an
    /// archive for this host's target, and the release is above the one that runs and above the one
    /// this host rolled back from. The hold at a rollback is the automatic update's, and the notice
    /// keeps to it; `kr host update` run by hand takes such a release all the same.
    pub(crate) fn worth_a_line(&self, sequence: u64) -> bool {
        self.has_an_archive()
            && sequence > self.running
            && self.rolled_back_from.is_none_or(|from| sequence > from)
    }

    /// Whether a release of `sequence` is the one that the daily notice holds back: the pointer has
    /// an archive for this host's target, the release is above the one that runs, and this host
    /// rolled back from that release or from a later one. A release above the one that runs, on a
    /// system with an archive, is either this or one that [`Self::worth_a_line`] says is out.
    pub(crate) fn held_back_by_a_rollback(&self, sequence: u64) -> bool {
        self.has_an_archive()
            && sequence > self.running
            && self.rolled_back_from.is_some_and(|from| sequence <= from)
    }
}

/// Reads the pointer for a release above `current`, downloads its archive and stages it as an
/// archive that was named with `--archive` is staged. A pointer that names no release above
/// `current` gives the current release's own manifest, as a channel that offers nothing does.
pub(super) async fn stage(
    chosen: &Chosen,
    (store, update_lock): (&Store, &StoreLock),
    (trusted, current): (&ChannelRoot, &ReleaseManifest),
    (cycle, staging): (&Path, &Path),
    held: (bool, Option<&AutomaticHold>),
) -> Result<Staged> {
    kr_ipc::paths::create_private_tree(store.root(), cycle)?;
    let deadlines = deadlines();
    let reader = pointer_client(chosen.proxy.as_ref(), (deadlines.connect, deadlines.idle))
        .map_err(Refused::error)?;
    let pointer = tokio::time::timeout(
        deadlines.pointer,
        Box::pin(fetch(&reader, &chosen.locations)),
    )
    .await
    .map_err(|_| NOT_REACHED.error())?
    .map_err(Refused::error)?;
    let Some(entry) = pointer.entry(release::this_target()) else {
        return Err(Refused("the update pointer has no archive for this system").error());
    };
    if pointer.release == current.release || pointer.sequence <= current.sequence.get() {
        return Ok(Staged::Release(Box::new(current.clone())));
    }
    release::ensure_space(cycle, entry.length)?;
    let archive = cycle.join(ARCHIVE_FILE);
    let fetcher = archive_client(chosen.proxy.as_ref(), (deadlines.connect, deadlines.idle))
        .map_err(Refused::error)?;
    tokio::time::timeout(
        deadlines.archive,
        Box::pin(download(&fetcher, entry, &archive, deadlines.idle)),
    )
    .await
    .map_err(|_| Refused("the update archive did not arrive in time").error())?
    .map_err(Refused::error)?;
    let expected = Expected {
        release: pointer.release.clone(),
        sequence: pointer.sequence,
        target: release::this_target(),
    };
    super::stage_archive(
        store,
        update_lock,
        trusted,
        current,
        &archive,
        staging,
        (held.0, held.1, super::NamedBy::Pointer(&expected)),
    )
    .map(|target| Staged::Release(Box::new(target)))
}

#[cfg(test)]
pub(crate) mod standin;

#[cfg(test)]
mod tests {
    use super::*;

    const RELEASE: &str = "0.2.0+0123456789ab";

    fn places() -> Locations {
        Locations::new(
            "https://site.example/tester/latest.json",
            ARCHIVE_BASE,
            false,
        )
        .expect("places")
    }

    /// A pointer that lists `targets`, each with the address its release makes under the base.
    fn listing(places: &Locations, targets: &[&str]) -> String {
        let release = ReleaseName::new(RELEASE).expect("a release name");
        let entries: Vec<String> = targets
            .iter()
            .map(|target| {
                format!(
                    r#""{target}": {{"url": "{}", "length": 1234, "sha256": "{}"}}"#,
                    places.archive_address(target, &release),
                    "ab".repeat(32)
                )
            })
            .collect();
        format!(
            r#"{{"schema": 1, "release": "{RELEASE}", "sequence": 7, "targets": {{{}}}}}"#,
            entries.join(", ")
        )
    }

    /// KR-REQ-26.09: the reader takes the pointer a release cut writes, and refuses a file that is
    /// too long, a member it does not know, a release name that is not one, a length outside the
    /// bounds, a digest that is not 64 lower-case digits, a target that is missing or out of its
    /// place, and an archive address that is not the one the release has under the fixed base.
    #[test]
    fn the_reader_refuses_a_pointer_outside_its_shape_and_its_bounds() {
        let places = places();
        let valid = listing(&places, &TARGETS);
        let pointer = Pointer::parse(valid.as_bytes(), &places).expect("a pointer");
        assert_eq!(pointer.release().as_str(), RELEASE);
        assert_eq!(pointer.sequence(), 7);
        assert!(pointer.entry("x86_64-unknown-linux-gnu").is_some());

        let padded = format!("{valid}{}", " ".repeat(LARGEST_POINTER));
        assert_eq!(Pointer::parse(padded.as_bytes(), &places), Err(TOO_LONG));

        let foreign = valid.replace(
            "https://github.com/kalapowered/",
            "https://github.com/someone-else/",
        );
        assert_eq!(
            Pointer::parse(foreign.as_bytes(), &places),
            Err(OUTSIDE_THE_BASE)
        );

        let another_schema = valid.replace(r#""schema": 1"#, r#""schema": 2"#);
        assert_eq!(
            Pointer::parse(another_schema.as_bytes(), &places),
            Err(NOT_A_POINTER)
        );

        for length in ["0", "1073741825"] {
            let sized = valid.replacen(r#""length": 1234"#, &format!(r#""length": {length}"#), 1);
            assert_eq!(
                Pointer::parse(sized.as_bytes(), &places),
                Err(NOT_A_POINTER),
                "an archive length of {length}"
            );
        }

        let refused = [
            valid.replace(r#""sequence": 7"#, r#""sequence": 7, "extra": 1"#),
            valid.replacen(&"ab".repeat(32), &"AB".repeat(32), 1),
            valid.replacen(r#""sha256""#, r#""sha256": "ab", "sha256""#, 1),
            valid.replace(r#""sequence": 7"#, r#""sequence": 1000000000000000000"#),
            valid.replace(RELEASE, "0.2.0"),
            listing(&places, &TARGETS[..3]),
            listing(&places, &[TARGETS[1], TARGETS[0], TARGETS[2], TARGETS[3]]),
            listing(&places, &[TARGETS[0], TARGETS[0], TARGETS[2], TARGETS[3]]),
        ];
        for text in refused {
            assert!(Pointer::parse(text.as_bytes(), &places).is_err(), "{text}");
        }
    }

    /// KR-REQ-26.09: an archive's download follows exactly one redirect, and only to an `https`
    /// address: a second one and a redirect to `http` are refused.
    #[test]
    fn a_redirect_is_followed_once_and_only_to_an_https_address() {
        let https = reqwest::Url::parse("https://objects.example/archive").expect("an address");
        let plain = reqwest::Url::parse("http://objects.example/archive").expect("an address");
        assert!(
            follows(1, &https, false),
            "the first redirect, to any https host"
        );
        assert!(!follows(2, &https, false), "a second redirect");
        assert!(!follows(1, &plain, false), "a redirect to http");
        let loopback = reqwest::Url::parse("http://127.0.0.1:1/archive").expect("an address");
        assert!(
            !follows(1, &loopback, false),
            "a redirect to http on loopback"
        );
    }

    /// KR-REQ-26.09: the client that reads an archive, over loopback with its real redirect policy:
    /// a first redirect is followed, a second one is refused and never asked for, and a redirect to
    /// plain `http` on another host is refused before any connection. The accepted `https`
    /// redirect needs a certificate that the platform trusts, which no case has: here the first
    /// redirect goes to loopback, which only a case may allow.
    #[test]
    fn the_archive_client_follows_one_redirect_and_refuses_the_second_and_http() {
        use standin::{Reply, Standin};

        let standin = Standin::start();
        standin.reply("/a", Reply::Redirect(standin.address("/b")));
        standin.reply("/b", Reply::Redirect(standin.address("/c")));
        standin.reply("/c", Reply::Body(b"arrived".to_vec()));
        standin.reply("/d", Reply::Redirect(standin.address("/c")));
        standin.reply(
            "/x",
            Reply::Redirect("http://objects.example/archive".to_owned()),
        );
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime");
        let limits = (Duration::from_secs(3), Duration::from_secs(3));
        let client = archive_client_with(None, limits, true).expect("a client");
        let get = |path: &str| {
            runtime.block_on(async {
                tokio::time::timeout(
                    Duration::from_secs(5),
                    client.get(standin.address(path)).send(),
                )
                .await
                .expect("an answer inside the case's own bound")
            })
        };

        let one = get("/d");
        assert!(one.is_ok(), "one redirect is followed: {one:?}");
        let one = one.expect("checked above");
        assert!(one.status().is_success(), "{}", one.status());
        assert_eq!(standin.requests(), ["/d", "/c"]);

        let two = get("/a");
        assert!(two.is_err(), "a second redirect is refused");
        let two = two.expect_err("checked above");
        assert!(two.is_redirect(), "{two}");
        assert_eq!(
            standin.requests(),
            ["/d", "/c", "/a", "/b"],
            "the address of the second redirect was never asked for"
        );

        let plain = get("/x");
        assert!(plain.is_err(), "a redirect to http is refused");
        let plain = plain.expect_err("checked above");
        assert!(plain.is_redirect(), "{plain}");
        assert_eq!(standin.requests().len(), 5, "and nothing was asked for");
    }

    /// KR-REQ-26.09: an archive is held to the release, the sequence and the target that the pointer
    /// named for it, each of them.
    #[test]
    fn an_archive_is_held_to_the_release_the_sequence_and_the_target_the_pointer_named() {
        let release = ReleaseName::new(RELEASE).expect("a release name");
        let other = ReleaseName::new("0.3.0+0123456789ab").expect("a release name");
        let expected = Expected {
            release: release.clone(),
            sequence: 7,
            target: "x86_64-unknown-linux-gnu",
        };
        assert!(expected.agrees(&release, 7, "x86_64-unknown-linux-gnu"));
        assert!(!expected.agrees(&other, 7, "x86_64-unknown-linux-gnu"));
        assert!(!expected.agrees(&release, 8, "x86_64-unknown-linux-gnu"));
        assert!(!expected.agrees(&release, 7, "aarch64-unknown-linux-gnu"));
    }

    /// The variable that gives this build's address as the release expects it: the release
    /// workflow (`release-tree.yml`) and the build host's job set it from
    /// `release/tester-channel/pointer-address`, in the command that runs the case below.
    const EXPECTED_ADDRESS: &str = "KR_TEST_EXPECTED_POINTER_ADDRESS";

    /// The check that a tester cut runs against the value it builds in: `KR_TESTER_POINTER_ADDRESS`
    /// set to a value that is not an `https` address makes a build that reads nothing and says
    /// nothing. The release workflow (`release-tree.yml`) runs this case alone, for the Linux x86-64
    /// target, with that variable set from `release/tester-channel/pointer-address` and the
    /// variable above set to the same line. The case then asks `locations()`, the function that
    /// this program reads through, and holds the place it keeps to that line as text. The
    /// workflow's test build has debug assertions (a release test build would run the other form),
    /// so the case runs the debug form of `locations()` alone: in that form a build that reads from
    /// no place, or from another one, fails it and stops the release. The release form has the
    /// same expression for the built-in value, and no case runs it. A build with no value has
    /// nothing to check, and a run that gives no expected address checks the built-in value alone.
    /// A build that holds no value, run with no expected address, says on a line that the report
    /// reads as a skip that it checked nothing.
    #[test]
    fn the_address_this_build_holds_makes_a_place_to_read_from() {
        if let Some(address) = BUILT_IN_ADDRESS {
            assert!(
                Locations::new(address, ARCHIVE_BASE, false).is_some(),
                "the address this build holds is not an https address that has a host and no user \
                 information, query or fragment"
            );
        }
        let expected = match std::env::var(EXPECTED_ADDRESS) {
            Ok(expected) => expected,
            Err(std::env::VarError::NotPresent) => {
                if BUILT_IN_ADDRESS.is_none() {
                    println!(
                        "the_address_this_build_holds_makes_a_place_to_read_from: skipped, because \
                         this build holds no address and no expected address was given"
                    );
                }
                return;
            }
            Err(std::env::VarError::NotUnicode(_)) => panic!("{EXPECTED_ADDRESS} is not text"),
        };
        // A debug build reads these two before the address it was built with, so a place that
        // they give would be taken for the build's own.
        for variable in ["KR_UPDATE_POINTER_ADDRESS", "KR_UPDATE_POINTER_BASE"] {
            assert!(
                std::env::var_os(variable).is_none(),
                "{variable} is set, and a debug build reads it in place of the address it was built \
                 with: unset it before this case runs"
            );
        }
        // The address is written in the form that the reader keeps (a lower-case host, a path of
        // plain segments), so the kept form is the line itself. A build that reads from no place
        // fails here as one that reads from another.
        let place = locations();
        assert_eq!(
            place.as_ref().map(|place| place.pointer.as_str()),
            Some(expected.as_str()),
            "this build reads from no place, or from another place than the address it should hold"
        );
    }

    /// KR-REQ-26.09: a build that holds no address of the pointer has no place to read it from.
    #[test]
    fn a_build_with_no_address_has_no_place_to_read_from() {
        assert!(locations().is_none());
        assert!(
            Locations::new("http://updates.example/latest.json", ARCHIVE_BASE, false).is_none()
        );
        assert!(
            Locations::new(
                "https://user@updates.example/latest.json",
                ARCHIVE_BASE,
                false
            )
            .is_none()
        );
        // The base of the archives is held to the address's rule: `https`, or `http` on loopback
        // alone where a debug build allows it.
        let address = "https://updates.example/latest.json";
        assert!(Locations::new(address, "http://archives.example/releases", true).is_none());
        assert!(Locations::new(address, "http://127.0.0.1:8080/releases", false).is_none());
        assert!(Locations::new(address, "http://127.0.0.1:8080/releases", true).is_some());
        assert!(Locations::new(address, "https://archives.example/releases", false).is_some());
        assert!(Locations::new(address, "https://user@archives.example/releases", false).is_none());
    }
}
