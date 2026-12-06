//! The proxy that this machine's own settings name, read once when the daemon starts.
//!
//! The configuration document decides whether a host follows it (`network.platform_proxy`) and
//! whether it needs to (`network.proxy_url` comes first). What the platform holds is read into
//! plain data, [`Raw`], by a reader that does nothing else, and [`route_of`] turns that data into
//! a route in one place that every platform shares, so that a test that scripts the data reaches
//! the same interpretation and refusals as a real read. A setting that this host cannot follow, or
//! cannot read, closes the route: nothing is ever sent around a proxy that the machine names.
//!
//! No environment variable takes part: a proxy a person wants is named in the document.

use std::fmt;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;
#[cfg(test)]
mod windows_goldens;
mod windows_settings;

#[cfg(windows)]
pub use windows::{Hive, Locations, Place, Registry};
pub use windows_settings::{Setting, WindowsSettings};

use kr_protocol::hostinfo::configuration::NetworkSelection;
use kr_transport::config::{ProxyUrl, ProxyUrlError};

/// Where a followed proxy was read from: the name every sentence calls its source by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The network settings of a Mac.
    MacOs,
    /// The Internet settings of the Windows user the daemon runs as.
    WindowsUser,
    /// The Internet settings of a Windows machine, where its policy makes them per machine.
    WindowsMachine,
    /// A platform that has no reader here.
    Platform,
}

impl Source {
    /// The words a sentence uses for this source.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::MacOs => "this Mac's network settings",
            Self::WindowsUser => "this user's Windows proxy settings",
            Self::WindowsMachine => "this machine's Windows proxy settings",
            Self::Platform => "this platform's proxy settings",
        }
    }

    /// The same words, opening a sentence.
    const fn opening(self) -> &'static str {
        match self {
            Self::MacOs => "This Mac's network settings",
            Self::WindowsUser => "This user's Windows proxy settings",
            Self::WindowsMachine => "This machine's Windows proxy settings",
            Self::Platform => "This platform's proxy settings",
        }
    }
}

/// What the platform's own store held, as plain data.
///
/// It carries what a proxy setting is made of and nothing a person typed elsewhere, and its
/// `Debug` prints no field, because an address a person set can carry a credential.
#[derive(Clone, PartialEq, Eq)]
pub enum Raw {
    /// This platform has no reader.
    NoReader,
    /// The store could not be read.
    Unreadable(Source),
    /// A Mac's proxy dictionary.
    MacOs(MacOsSettings),
    /// A Windows user's Internet settings, or the machine's.
    Windows(WindowsSettings),
}

/// The keys of a Mac's proxy dictionary that this host reads. Each is absent when the dictionary
/// does not hold it, and the number keys keep the number the store gave.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct MacOsSettings {
    /// `HTTPSEnable`.
    pub https_enable: Option<i64>,
    /// `HTTPSProxy`.
    pub https_host: Option<String>,
    /// `HTTPSPort`.
    pub https_port: Option<i64>,
    /// `SOCKSEnable`.
    pub socks_enable: Option<i64>,
    /// `ProxyAutoConfigEnable`.
    pub pac_enable: Option<i64>,
    /// `ProxyAutoDiscoveryEnable`.
    pub discovery_enable: Option<i64>,
    /// Whether the dictionary holds an `ExceptionsList`.
    pub holds_exceptions: bool,
}

impl fmt::Debug for Raw {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Raw")
    }
}

impl fmt::Debug for MacOsSettings {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("MacOsSettings")
    }
}

/// What the start read, or did not read.
///
/// The start reads the platform only when it follows it: the key true, `network.proxy_url` empty
/// and a document it can use. Otherwise the reading is [`Reading::NotRead`] and nothing is read
/// at all.
#[derive(Clone, Default, PartialEq, Eq)]
pub enum Reading {
    /// The start did not follow the platform, so it read nothing.
    #[default]
    NotRead,
    /// What the store held.
    Read(Raw),
}

impl fmt::Debug for Reading {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Reading")
    }
}

/// The place that holds this machine's proxy settings.
pub trait PlatformSettings: Send + Sync {
    /// Reads the settings as plain data. It blocks, so a caller on an async task runs it in a
    /// blocking task.
    fn read(&self) -> Reading;
}

/// How long a read of the platform's own store may take. A read that has not answered by then
/// reads as a store that could not be read, which closes the route.
#[cfg(target_os = "macos")]
const READ_BOUND: std::time::Duration = std::time::Duration::from_secs(5);

/// Whether a read of the platform's store is still running. At most one is: a read that blocks
/// keeps its thread until the store answers, and no further thread is started behind it.
#[cfg(any(target_os = "macos", test))]
struct ReadGate(std::sync::atomic::AtomicBool);

#[cfg(any(target_os = "macos", test))]
impl ReadGate {
    const fn new() -> Self {
        Self(std::sync::atomic::AtomicBool::new(false))
    }
}

/// Frees the gate when the read ends, however it ends.
#[cfg(any(target_os = "macos", test))]
struct Running(&'static ReadGate);

#[cfg(any(target_os = "macos", test))]
impl Drop for Running {
    fn drop(&mut self) {
        self.0.0.store(false, std::sync::atomic::Ordering::Release);
    }
}

/// Runs `read` on a thread of its own and waits for its answer at most `bound`. A read that does
/// not answer in time, a read that panics, and a read asked for while an earlier one still runs
/// all give `unreadable`, so a store that blocks costs the caller the bound and the host one
/// thread, never a hang.
#[cfg(any(target_os = "macos", test))]
fn platform_read_within(
    gate: &'static ReadGate,
    bound: std::time::Duration,
    unreadable: Raw,
    read: impl FnOnce() -> Raw + Send + 'static,
) -> Raw {
    use std::sync::atomic::Ordering;

    if gate.0.swap(true, Ordering::AcqRel) {
        return unreadable;
    }
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    let started = std::thread::Builder::new()
        .name("platform-proxy-read".to_owned())
        .spawn(move || {
            let _running = Running(gate);
            let _ = sender.send(read());
        });
    if started.is_err() {
        gate.0.store(false, Ordering::Release);
        return unreadable;
    }
    receiver.recv_timeout(bound).unwrap_or(unreadable)
}

/// The settings of the machine this daemon runs on, read from the platform's own store: a Mac's
/// network settings, or the Windows registry's Internet settings. A platform with no reader here
/// reads as [`Raw::NoReader`].
#[derive(Clone, Copy, Debug, Default)]
pub struct System;

impl PlatformSettings for System {
    fn read(&self) -> Reading {
        #[cfg(target_os = "macos")]
        {
            Reading::Read(macos::read())
        }
        #[cfg(windows)]
        {
            Reading::Read(windows::read(&Locations::of_this_machine()))
        }
        #[cfg(not(any(target_os = "macos", windows)))]
        {
            Reading::Read(Raw::NoReader)
        }
    }
}

/// Why a setting that the platform holds is not followed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// A proxy auto-configuration script is set.
    Pac,
    /// Only a SOCKS proxy is set.
    Socks,
    /// The proxy is not an address this host can use.
    Address,
    /// The proxy's address carries a user name or a password.
    Credentials,
    /// This platform has no reader.
    NoReader,
    /// The store could not be read.
    Unreadable,
    /// The settings disagree with each other: a proxy server or a script is switched on in one
    /// place and off in another, or its address differs between two places (Windows).
    Conflict,
    /// The start did not read the platform although the key asks for it. It is met only while the
    /// doctor compares a document with the start's, where the key, the document's proxy or the
    /// document's usability already differs, and no sentence of its own carries it: it reads as a
    /// store that could not be read.
    Unread,
}

/// What a doctor check that a closed route explains tells the person to do: the remedy of the
/// check that names the setting, then the restart that applies the change.
pub const CLOSED_FORM_REMEDY: &str = "Follow the remedy of the configuration-proxy check, then run \
     `kr host stop`; the daemon uses what it changes from its next start.";

/// A setting this host cannot follow, with where it was read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Closed {
    /// Why it is not followed.
    pub reason: Reason,
    /// Where it was read from.
    pub from: Source,
}

impl Closed {
    /// The words of the reason, in the tense-neutral form that every site that names it uses: what
    /// comes before the name of the source, the name, and what comes after it.
    const fn words(&self) -> (&'static str, &'static str, &'static str) {
        let from = self.from.label();
        match self.reason {
            Reason::Pac => (
                "a proxy auto-configuration script is set in ",
                from,
                ", which this host does not run",
            ),
            Reason::Socks => (
                "only a SOCKS proxy is set in ",
                from,
                ", which this host does not support",
            ),
            Reason::Address => (
                "the proxy set in ",
                from,
                " is not an address this host can use (it takes an http or https address with a \
                 host, an optional port and nothing after them)",
            ),
            Reason::Credentials => (
                "the proxy set in ",
                from,
                " carries a user name or a password in its address, which this host does not \
                 take from an address",
            ),
            Reason::Conflict => (
                "",
                from,
                " disagree: a proxy server or a script is set and switched on in one place and \
                 off in another, or its address differs between two places",
            ),
            Reason::NoReader => (
                "this host reads no proxy setting on this platform, though \
                 network.platform_proxy is true",
                "",
                "",
            ),
            Reason::Unreadable | Reason::Unread => ("this host could not read ", from, ""),
        }
    }

    /// The reason in a sentence, in the tense-neutral form that every site that names it uses.
    #[must_use]
    pub fn sentence(&self) -> String {
        let (before, from, after) = self.words();
        format!("{before}{from}{after}")
    }

    /// The words of the reason that come before the name of its source, as the first words of a
    /// sentence of their own.
    const fn opening(&self) -> &'static str {
        match self.reason {
            Reason::Pac => "A proxy auto-configuration script is set in ",
            Reason::Socks => "Only a SOCKS proxy is set in ",
            Reason::Address | Reason::Credentials => "The proxy set in ",
            Reason::Conflict => "",
            Reason::NoReader => {
                "This host reads no proxy setting on this platform, though \
                 network.platform_proxy is true"
            }
            Reason::Unreadable | Reason::Unread => "This host could not read ",
        }
    }

    /// What a command line says when it would send a request through the proxy the machine's
    /// settings name and cannot follow them: the reason, then what to do before the command is run
    /// again.
    #[must_use]
    pub fn for_a_command(&self) -> kr_protocol::hostinfo::export::Sentence {
        let (_, from, after) = self.words();
        // A reason that opens with the name of the source says it with a capital.
        let from = if self.reason == Reason::Conflict {
            self.from.opening()
        } else {
            from
        };
        kr_protocol::hostinfo::export::Sentence::new()
            .stated(self.opening())
            .stated(from)
            .stated(after)
            .stated(
                "; name the proxy in network.proxy_url or set network.platform_proxy to false \
                 first",
            )
    }

    /// The reason, appended to a sentence of a doctor check from the same words.
    #[must_use]
    pub fn said_in(
        &self,
        detail: kr_protocol::hostinfo::export::Sentence,
    ) -> kr_protocol::hostinfo::export::Sentence {
        let (before, from, after) = self.words();
        detail.stated(before).stated(from).stated(after)
    }

    /// What a request is told while the route is closed for this reason (clause S of the
    /// sentences a person reads): the daemon sends nothing to a service, and `kr doctor` says how
    /// to put it right.
    #[must_use]
    pub fn refusal(&self) -> String {
        format!(
            "this host's daemon started with its route to services closed ({}), so it sends \
             nothing to a service until it starts again with a setting it can use; `kr doctor` \
             says how",
            self.sentence()
        )
    }

    /// The tail of a doctor check that this closure explains (clause T of the sentences a person
    /// reads), appended to `detail`.
    #[must_use]
    pub fn tail_in(
        &self,
        detail: kr_protocol::hostinfo::export::Sentence,
    ) -> kr_protocol::hostinfo::export::Sentence {
        self.said_in(detail.stated("because this host's route to its services is closed ("))
            .stated(")")
    }

    /// The tail of a doctor check that this closure explains, as a sentence of its own.
    #[must_use]
    pub fn tail(&self) -> String {
        format!(
            "because this host's route to its services is closed ({})",
            self.sentence()
        )
    }

    /// The check of a service the configuration document selects and this closure leaves
    /// unreached: `before` and `after` are what it says on each side of the tail, and the remedy
    /// is the one every closed form shares.
    #[must_use]
    pub fn unreached_check(
        &self,
        id: &'static str,
        title: &'static str,
        before: &'static str,
        after: &'static str,
    ) -> kr_protocol::hostinfo::DoctorCheck {
        use kr_protocol::hostinfo::export::Sentence;

        kr_protocol::hostinfo::DoctorCheck::new(
            id,
            title,
            kr_protocol::hostinfo::DoctorStatus::Warning,
            self.tail_in(Sentence::new().stated(before)).stated(after),
            Some(CLOSED_FORM_REMEDY),
        )
    }

    /// What to do about it, ending in the command that applies the change.
    #[must_use]
    pub const fn remedy(&self) -> &'static str {
        match self.reason {
            Reason::Pac | Reason::Socks | Reason::Address | Reason::NoReader | Reason::Unread => {
                "Name the proxy in network.proxy_url or set network.platform_proxy to false, then \
                 run `kr host stop`; the daemon uses the new setting from its next start."
            }
            Reason::Conflict => {
                "Set the proxy again in Windows Settings (Network and internet, Proxy), or name the \
                 proxy in network.proxy_url or set network.platform_proxy to false, then run `kr \
                 host stop`; the daemon uses the new setting from its next start."
            }
            Reason::Credentials => {
                "Name the proxy without its login in network.proxy_url, store the login with `kr \
                 host network --proxy-login --proxy-credential-file <file>`, then run `kr host \
                 stop`; the daemon uses both from its next start."
            }
            Reason::Unreadable => {
                "Run `kr host stop` to read the settings again; if it fails again, name the proxy \
                 in network.proxy_url or set network.platform_proxy to false."
            }
        }
    }
}

/// What the platform's settings say beside the route: facts the doctor notes and nothing here acts
/// on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Notes {
    /// The platform holds a list of addresses that bypass the proxy, which this host does not
    /// apply.
    pub bypass_list: bool,
    /// Automatic proxy discovery is on, which this host does not run.
    pub discovery: bool,
}

/// The route the document and the platform give.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Followed {
    /// The platform is not followed: the key is not true, or the document names a proxy.
    #[default]
    NotFollowed,
    /// The platform names no proxy for https.
    Direct(Notes, Source),
    /// The platform names this proxy.
    Through(ProxyUrl, Notes, Source),
    /// The setting cannot be followed.
    Closed(Closed),
}

/// Whether the document asks this host to follow the platform's proxy: the key is true and
/// `network.proxy_url` names none, which comes first. The start reads the platform only then.
#[must_use]
pub fn follows(network: &NetworkSelection) -> bool {
    network.platform_proxy() && network.proxy_url().is_none()
}

/// The settings this start reads: the platform's own, or the ones a suite gave the start in
/// progress.
#[must_use]
pub fn settings_of_the_start() -> std::sync::Arc<dyn PlatformSettings> {
    #[cfg(any(test, feature = "testing"))]
    if let Some(settings) = crate::testing::platform_settings() {
        return settings;
    }
    std::sync::Arc::new(System)
}

/// Which route the document and the reading give. It is total: every reading, including a
/// reading not made, has an answer, and none of them is a route around a proxy the platform names.
#[must_use]
pub fn route_of(network: &NetworkSelection, reading: &Reading) -> Followed {
    if !follows(network) {
        return Followed::NotFollowed;
    }
    match reading {
        Reading::NotRead => Followed::Closed(Closed {
            reason: Reason::Unread,
            from: Source::Platform,
        }),
        Reading::Read(raw) => interpret(raw),
    }
}

/// Reads plain platform data as a route.
#[must_use]
pub fn interpret(raw: &Raw) -> Followed {
    match raw {
        Raw::NoReader => Followed::Closed(Closed {
            reason: Reason::NoReader,
            from: Source::Platform,
        }),
        Raw::Unreadable(from) => Followed::Closed(Closed {
            reason: Reason::Unreadable,
            from: *from,
        }),
        Raw::MacOs(settings) => interpret_macos(settings),
        Raw::Windows(settings) => windows_settings::interpret(settings),
    }
}

fn enabled(flag: Option<i64>) -> bool {
    flag == Some(1)
}

/// A Mac's dictionary: a script refuses whatever else is set; an enabled https proxy with a host
/// and a port is the proxy; with https off and SOCKS on, only SOCKS is set; nothing set is direct.
fn interpret_macos(settings: &MacOsSettings) -> Followed {
    let from = Source::MacOs;
    let closed = |reason| Followed::Closed(Closed { reason, from });
    if enabled(settings.pac_enable) {
        return closed(Reason::Pac);
    }
    let notes = Notes {
        bypass_list: settings.holds_exceptions,
        discovery: enabled(settings.discovery_enable),
    };
    if enabled(settings.https_enable) {
        let host = settings
            .https_host
            .as_deref()
            .filter(|host| !host.is_empty());
        let port = settings
            .https_port
            .and_then(|port| u16::try_from(port).ok())
            .filter(|port| *port != 0);
        let (Some(host), Some(port)) = (host, port) else {
            return closed(Reason::Address);
        };
        // An IPv6 literal is bracketed in an address.
        let host = if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]")
        } else {
            host.to_owned()
        };
        return match format!("http://{host}:{port}").parse::<ProxyUrl>() {
            Ok(proxy) => Followed::Through(proxy, notes, from),
            Err(ProxyUrlError::Credentials) => closed(Reason::Credentials),
            Err(_) => closed(Reason::Address),
        };
    }
    if enabled(settings.socks_enable) {
        return closed(Reason::Socks);
    }
    Followed::Direct(notes, from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kr_protocol::scalars::Nullable;

    fn following() -> NetworkSelection {
        NetworkSelection {
            platform_proxy: Nullable::some(true),
            ..NetworkSelection::default()
        }
    }

    fn mac(settings: MacOsSettings) -> Reading {
        Reading::Read(Raw::MacOs(settings))
    }

    fn https(host: &str, port: i64) -> MacOsSettings {
        MacOsSettings {
            https_enable: Some(1),
            https_host: Some(host.to_owned()),
            https_port: Some(port),
            ..MacOsSettings::default()
        }
    }

    fn closed_for(followed: Followed) -> Reason {
        match followed {
            Followed::Closed(closed) => closed.reason,
            other => panic!("expected a closed route: {other:?}"),
        }
    }

    /// KR-REQ-10.02: the document decides the order. A proxy the document names is used and the
    /// platform is not consulted; the key not true follows nothing; the key true with nothing
    /// read is a route that is closed and never one that is open.
    #[test]
    fn the_document_orders_the_choice_of_a_proxy() {
        let reading = mac(https("proxy.example.com", 8080));

        let mut named = following();
        named.proxy_url = Nullable::some("http://named.example.com:3128".to_owned());
        assert_eq!(route_of(&named, &reading), Followed::NotFollowed);

        let off = NetworkSelection::default();
        assert_eq!(route_of(&off, &reading), Followed::NotFollowed);
        let mut explicit_off = following();
        explicit_off.platform_proxy = Nullable::some(false);
        assert_eq!(route_of(&explicit_off, &reading), Followed::NotFollowed);

        let unread = route_of(&following(), &Reading::NotRead);
        assert!(
            matches!(&unread, Followed::Closed(closed) if closed.reason == Reason::Unread),
            "the key true with nothing read closes the route: {unread:?}"
        );
        assert!(matches!(
            route_of(&following(), &reading),
            Followed::Through(..)
        ));
    }

    /// KR-REQ-10.02: a setting that cannot be followed or read closes the route, each for its own
    /// reason; none of them is a route that goes direct.
    #[test]
    fn a_setting_that_cannot_be_followed_closes_the_route() {
        let network = following();
        let pac = MacOsSettings {
            pac_enable: Some(1),
            ..https("proxy.example.com", 8080)
        };
        assert_eq!(closed_for(route_of(&network, &mac(pac))), Reason::Pac);
        let socks = MacOsSettings {
            socks_enable: Some(1),
            ..MacOsSettings::default()
        };
        assert_eq!(closed_for(route_of(&network, &mac(socks))), Reason::Socks);
        for address in [
            https("proxy.example.com/path", 8080),
            https("proxy.example.com", 0),
            https("proxy.example.com", 70_000),
            https("", 8080),
        ] {
            assert_eq!(
                closed_for(route_of(&network, &mac(address))),
                Reason::Address
            );
        }
        let no_port = MacOsSettings {
            https_port: None,
            ..https("proxy.example.com", 0)
        };
        assert_eq!(
            closed_for(route_of(&network, &mac(no_port))),
            Reason::Address
        );
        assert_eq!(
            closed_for(route_of(
                &network,
                &mac(https("user:secret@proxy.example.com", 8080))
            )),
            Reason::Credentials
        );
        assert_eq!(
            closed_for(route_of(
                &network,
                &Reading::Read(Raw::Unreadable(Source::MacOs))
            )),
            Reason::Unreadable
        );
        assert_eq!(
            closed_for(route_of(&network, &Reading::Read(Raw::NoReader))),
            Reason::NoReader
        );
    }

    /// KR-REQ-10.02: every refusal has a sentence that names the source and no address, and a
    /// remedy that ends in the command that applies it.
    #[test]
    fn each_refusal_has_a_sentence_without_the_address_and_a_remedy_with_its_command() {
        let from = Source::MacOs;
        for reason in [
            Reason::Pac,
            Reason::Socks,
            Reason::Address,
            Reason::Credentials,
            Reason::Unreadable,
        ] {
            let closed = Closed { reason, from };
            assert!(closed.sentence().contains(from.label()), "{reason:?}");
            assert!(closed.remedy().contains("kr host stop"), "{reason:?}");
        }
        let linux = Closed {
            reason: Reason::NoReader,
            from: Source::Platform,
        };
        assert!(
            linux
                .sentence()
                .contains("reads no proxy setting on this platform")
        );
        assert!(
            Closed {
                reason: Reason::Credentials,
                from,
            }
            .remedy()
            .contains("--proxy-login")
        );
        // A conflict names the Windows source and both ways the settings can disagree: a proxy or a
        // script switched on in one place and off in another, and an address that differs.
        for from in [Source::WindowsUser, Source::WindowsMachine] {
            let sentence = Closed {
                reason: Reason::Conflict,
                from,
            }
            .sentence();
            assert!(sentence.starts_with(from.label()), "{from:?}: {sentence}");
            assert!(
                sentence.contains("set and switched on in one place and off in another"),
                "{from:?}: {sentence}"
            );
            assert!(
                sentence.contains("its address differs between two places"),
                "{from:?}: {sentence}"
            );
        }
    }

    /// KR-REQ-10.02: what to do about a conflict, and about a setting that cannot be read, holds
    /// whoever owns the settings: besides setting them again, it names the proxy in the document or
    /// switches the platform's proxy off, which a policy that makes the settings the machine's does
    /// not prevent.
    #[test]
    fn the_remedy_of_a_conflict_and_of_an_unreadable_setting_ends_in_a_way_out_a_policy_leaves() {
        for from in [Source::WindowsUser, Source::WindowsMachine] {
            for reason in [Reason::Conflict, Reason::Unreadable] {
                let remedy = Closed { reason, from }.remedy();
                assert!(
                    remedy.contains("set network.platform_proxy to false"),
                    "{reason:?} from {from:?}: {remedy}"
                );
                assert!(
                    remedy.contains("network.proxy_url"),
                    "{reason:?} from {from:?}: {remedy}"
                );
                assert!(
                    remedy.contains("kr host stop"),
                    "{reason:?} from {from:?}: {remedy}"
                );
            }
        }
    }

    /// KR-REQ-10.02: the words a command line says for a refused setting are the reason's own,
    /// opened with a capital, and what to do next.
    #[test]
    fn a_command_line_says_the_reason_as_a_sentence_of_its_own_and_what_to_do() {
        for reason in [
            Reason::Pac,
            Reason::Socks,
            Reason::Address,
            Reason::Credentials,
            Reason::NoReader,
            Reason::Unreadable,
            Reason::Unread,
        ] {
            let closed = Closed {
                reason,
                from: Source::MacOs,
            };
            let sentence = closed.sentence();
            let (first, rest) = sentence.split_at(1);
            assert_eq!(
                closed.for_a_command().as_str(),
                format!(
                    "{}{rest}; name the proxy in network.proxy_url or set network.platform_proxy \
                     to false first",
                    first.to_uppercase()
                ),
                "{reason:?}"
            );
        }
        // A conflict opens with the name of its source, which then takes the capital.
        for from in [Source::WindowsUser, Source::WindowsMachine] {
            let closed = Closed {
                reason: Reason::Conflict,
                from,
            };
            let sentence = closed.sentence();
            let (first, rest) = sentence.split_at(1);
            assert_eq!(
                closed.for_a_command().as_str(),
                format!(
                    "{}{rest}; name the proxy in network.proxy_url or set network.platform_proxy \
                     to false first",
                    first.to_uppercase()
                ),
                "{from:?}"
            );
            assert!(
                closed.for_a_command().as_str().starts_with(from.opening()),
                "{from:?}"
            );
        }
    }

    /// KR-REQ-10.02: the Mac's dictionary, key by key. An https proxy with a host and a port is
    /// the proxy, an IPv6 literal bracketed; nothing set is direct; the bypass list and automatic
    /// discovery are noted and never applied.
    #[test]
    fn a_macs_dictionary_gives_its_https_proxy_or_goes_direct() {
        let network = following();
        match route_of(&network, &mac(https("proxy.example.com", 8080))) {
            Followed::Through(proxy, notes, Source::MacOs) => {
                assert_eq!(proxy.to_string(), "http://proxy.example.com:8080/");
                assert_eq!(notes, Notes::default());
            }
            other => panic!("expected the proxy: {other:?}"),
        }
        match route_of(&network, &mac(https("fe80::1", 3128))) {
            Followed::Through(proxy, ..) => {
                assert_eq!(proxy.to_string(), "http://[fe80::1]:3128/");
            }
            other => panic!("expected the proxy: {other:?}"),
        }
        let direct = MacOsSettings {
            holds_exceptions: true,
            discovery_enable: Some(1),
            // An https proxy that is switched off is no proxy, whatever it still names.
            https_enable: Some(0),
            https_host: Some("proxy.example.com".to_owned()),
            https_port: Some(8080),
            ..MacOsSettings::default()
        };
        assert_eq!(
            route_of(&network, &mac(direct)),
            Followed::Direct(
                Notes {
                    bypass_list: true,
                    discovery: true
                },
                Source::MacOs
            )
        );
        assert_eq!(
            route_of(&network, &mac(MacOsSettings::default())),
            Followed::Direct(Notes::default(), Source::MacOs)
        );
        // HTTPS on beside SOCKS on: the https proxy is the one used.
        let both = MacOsSettings {
            socks_enable: Some(1),
            ..https("proxy.example.com", 8080)
        };
        assert!(matches!(
            route_of(&network, &mac(both)),
            Followed::Through(..)
        ));
    }

    /// The data holds what a person set, so none of it prints.
    #[test]
    fn the_readings_print_no_field() {
        let reading = mac(https("user:secret@proxy.example.com", 8080));
        assert_eq!(format!("{reading:?}"), "Reading");
        let Reading::Read(raw) = reading else {
            panic!("a reading was made");
        };
        assert_eq!(format!("{raw:?}"), "Raw");
    }

    /// KR-REQ-10.02: a read of the platform's store that does not answer reads as a store that
    /// could not be read at the bound and not when the store answers; no second read starts behind
    /// one that still runs; and once the store has answered, a read runs again.
    #[test]
    fn a_read_of_the_platforms_store_that_does_not_answer_is_bounded_and_not_repeated() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::{Duration, Instant};

        static GATE: ReadGate = ReadGate::new();
        let unreadable = Raw::Unreadable(Source::Platform);
        let (release, released) = std::sync::mpsc::channel::<()>();

        let answered = Arc::new(AtomicBool::new(false));
        let store_answered = Arc::clone(&answered);
        let began = Instant::now();
        let first = platform_read_within(
            &GATE,
            Duration::from_millis(100),
            unreadable.clone(),
            move || {
                // The store does not answer until the case lets it (or five seconds pass).
                let _ = released.recv_timeout(Duration::from_secs(5));
                store_answered.store(true, Ordering::SeqCst);
                Raw::NoReader
            },
        );
        assert!(
            !answered.load(Ordering::SeqCst),
            "the read answered before the store did: it waited for the store and not for the bound"
        );
        assert!(
            first == unreadable,
            "a read that blocks reads as a store that could not be read"
        );
        assert!(
            began.elapsed() < Duration::from_secs(2),
            "the answer came at the bound, not when the store answered: {:?}",
            began.elapsed()
        );

        let started = Arc::new(AtomicBool::new(false));
        let marker = Arc::clone(&started);
        let second = platform_read_within(
            &GATE,
            Duration::from_millis(100),
            unreadable.clone(),
            move || {
                marker.store(true, Ordering::SeqCst);
                Raw::NoReader
            },
        );
        assert!(
            second == unreadable,
            "a read behind a blocked one is not made"
        );
        assert!(
            !started.load(Ordering::SeqCst),
            "no second read of the store starts while the first has not returned"
        );

        release.send(()).expect("the first read is still waiting");
        let deadline = Instant::now() + Duration::from_secs(5);
        let third = loop {
            let answer =
                platform_read_within(&GATE, Duration::from_secs(1), unreadable.clone(), || {
                    Raw::NoReader
                });
            if answer != unreadable || Instant::now() >= deadline {
                break answer;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(
            third == Raw::NoReader,
            "once the store has answered a read runs again"
        );
    }
}
