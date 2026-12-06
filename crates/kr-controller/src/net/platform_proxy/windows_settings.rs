//! A Windows user's Internet settings, read as plain data and interpreted as a route.
//!
//! The registry is read by a reader that does nothing else (`windows.rs`), into [`WindowsSettings`],
//! and this module turns that data into a route. It compiles on every platform, so a test that
//! scripts the data reaches the same interpretation and refusals as a read of a real registry.
//!
//! The plain values (`ProxyEnable`, `ProxyServer`, `AutoConfigURL`) name what is set. The binary
//! `DefaultConnectionSettings` of the `Connections` subkey carries flags that the plain values do
//! not, but its layout is not documented, so a blob is read only for a layout that the build holds
//! evidence for ([`LAYOUTS`]). The flags may add a manual or script reading and never remove one
//! that the plain values name, and a setting that the host cannot read the whole of closes the
//! route: nothing goes direct around a proxy that the machine may name.

use std::fmt;

use kr_transport::config::{ProxyUrl, ProxyUrlError};

use super::{Closed, Followed, Notes, Reason, Source};

/// What one value of the settings key held.
#[derive(Clone, Default, PartialEq, Eq)]
pub enum Setting<T> {
    /// The key or the value does not exist.
    #[default]
    Absent,
    /// The value, of the type the settings document.
    Set(T),
    /// The value exists with another type than the settings document.
    WrongType,
}

/// What the Internet settings of a Windows user (or, where a policy makes the settings per
/// machine, of the machine) held, as plain data. A value that could not be read for any reason but
/// its absence does not appear here: the whole read is then unreadable.
///
/// Its `Debug` prints no field, because an address a person set can carry a credential.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct WindowsSettings {
    /// Whether the policy `ProxySettingsPerUser` is 0, so that these are the machine's settings.
    pub per_machine: bool,
    /// `ProxyEnable`.
    pub proxy_enable: Setting<u32>,
    /// `ProxyServer`.
    pub proxy_server: Setting<String>,
    /// `ProxyOverride`.
    pub proxy_override: Setting<String>,
    /// `AutoConfigURL`.
    pub auto_config_url: Setting<String>,
    /// `Connections\DefaultConnectionSettings`: a value of another type than binary is
    /// [`Setting::WrongType`].
    pub connections_blob: Setting<Vec<u8>>,
}

impl fmt::Debug for WindowsSettings {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("WindowsSettings")
    }
}

/// What the build knows of one version of the connection settings blob: where its version, its
/// flags and its three strings stand, and which bits of the flags mean what. The strings are three
/// in a row from `strings_at`, each a length (a little-endian `u32`) and that many bytes of text:
/// the proxy server, the bypass list and the script address.
///
/// A layout is held only for a version that captured states show, with the flags and offsets they
/// show. A flag bit that no capture shows has no field here and is never read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BlobLayout {
    /// The `u32` at the start of the blob.
    version: u32,
    /// Where the flags stand.
    flags_at: usize,
    /// The flag bit of a manually set proxy server.
    manual: u32,
    /// The flag bit of a script address.
    script: u32,
    /// Where the proxy server's length stands.
    strings_at: usize,
}

/// The layouts the build recognises, each only as far as the captured states show it.
///
/// Version 70 (`0x46`) is the one that six captured states hold: no proxy or script, a manual
/// proxy, a script, both, and each of the two switched off after it was on. In every one the blob
/// is little-endian `u32`s: the version at 0, a counter at 4 that rises with each change, the flags
/// at 8, then from 12 the proxy server, the bypass list and the script address, each a length and
/// that many bytes of ASCII text, and 32 bytes of zeros after the script address. The manual flag
/// is `0x02` and the script flag `0x04`: each is on in exactly the states that set the proxy or the
/// script. A proxy that is switched off keeps its text in the blob and in `ProxyServer`, and a
/// script that is switched off keeps its text in the blob, each with its flag off; Windows deletes
/// the `AutoConfigURL` value, so a script address beside a script flag that is off was not left by
/// Windows.
///
/// The bytes after the script address are not read: a blob is recognised by its version and its
/// three strings, whatever follows them, so a blob that ends there, or holds other bytes there, is
/// recognised as the six captures are, which hold zeros. The bit of automatic discovery is not
/// read, because no capture shows it, and no other bit of the flags is read. A blob of any other
/// version is not recognised, whatever its flags say.
const LAYOUTS: &[BlobLayout] = &[BlobLayout {
    version: 0x46,
    flags_at: 8,
    manual: 0x02,
    script: 0x04,
    strings_at: 12,
}];

/// What a blob of a recognised layout says.
struct ReadBlob {
    manual: bool,
    script: bool,
    proxy: String,
    script_url: String,
}

impl BlobLayout {
    /// What `bytes` say when they are a blob of this layout: the version equal, the flags and the
    /// strings inside the data. A blob that is short, or whose lengths overrun the data, or whose
    /// text is not ASCII, is not this layout. What follows the script address is not read.
    fn read(&self, bytes: &[u8]) -> Option<ReadBlob> {
        if u32_at(bytes, 0)? != self.version {
            return None;
        }
        let flags = u32_at(bytes, self.flags_at)?;
        let (proxy, next) = string_at(bytes, self.strings_at)?;
        let (_bypass, next) = string_at(bytes, next)?;
        let (script_url, _) = string_at(bytes, next)?;
        Some(ReadBlob {
            manual: flags & self.manual != 0,
            script: flags & self.script != 0,
            proxy,
            script_url,
        })
    }
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    let end = at.checked_add(4)?;
    Some(u32::from_le_bytes(bytes.get(at..end)?.try_into().ok()?))
}

/// The text that starts at `at` (a length, then that many bytes) and where it ends.
fn string_at(bytes: &[u8], at: usize) -> Option<(String, usize)> {
    let length = usize::try_from(u32_at(bytes, at)?).ok()?;
    let start = at.checked_add(4)?;
    let end = start.checked_add(length)?;
    let text = bytes.get(start..end)?;
    // The captured states hold nothing but ASCII: a byte outside it has no reading they show.
    text.is_ascii()
        .then(|| (text.iter().copied().map(char::from).collect(), end))
}

/// What the blob of a read is, for the precedence below.
enum Blob {
    /// The key holds no blob.
    Absent,
    /// A blob this build holds no layout for, or one of the wrong type, or a short or overrunning
    /// one: it says nothing.
    Unrecognised,
    /// A blob of a layout the build holds evidence for.
    Recognised(ReadBlob),
}

/// The route the settings give, for the layouts the build recognises.
pub(super) fn interpret(settings: &WindowsSettings) -> Followed {
    interpret_with(settings, LAYOUTS)
}

/// The route the settings give, for the given layouts.
///
/// The plain values decide what is set. A recognised blob may add a manual or script reading and
/// never removes one: where its flags and the plain values disagree, or its own strings differ from
/// the plain values', the settings disagree and the route closes. A manual proxy that is switched
/// on and names no server is unreadable beside any blob. An absent blob leaves the plain values to
/// decide, and naming nothing is direct. An unrecognised blob leaves them to decide when
/// they name a proxy or a script, and when they name nothing the host cannot tell, so the route
/// closes: such a blob never establishes direct.
fn interpret_with(settings: &WindowsSettings, layouts: &[BlobLayout]) -> Followed {
    let from = if settings.per_machine {
        Source::WindowsMachine
    } else {
        Source::WindowsUser
    };
    let closed = |reason| Followed::Closed(Closed { reason, from });

    // A value of another type than the settings document cannot be said to name nothing.
    let (Some(enabled), Some(server), Some(script)) = (
        number_of(&settings.proxy_enable),
        text_of(&settings.proxy_server),
        text_of(&settings.auto_config_url),
    ) else {
        return closed(Reason::Unreadable);
    };
    let bypass_list = match &settings.proxy_override {
        Setting::Absent => false,
        Setting::Set(list) => !is_blank(list),
        // Something is there, and this host applies none of it.
        Setting::WrongType => true,
    };
    // Automatic discovery is not read: no capture shows its bit, so it is never noted.
    let notes = Notes {
        bypass_list,
        discovery: false,
    };
    let blob = match &settings.connections_blob {
        Setting::Absent => Blob::Absent,
        Setting::WrongType => Blob::Unrecognised,
        Setting::Set(bytes) => layouts
            .iter()
            .find_map(|layout| layout.read(bytes))
            .map_or(Blob::Unrecognised, Blob::Recognised),
    };
    let manual_named = enabled && !is_blank(server);
    let script_named = !is_blank(script);

    match blob {
        Blob::Recognised(blob) => {
            let conflict = (blob.manual && blob.proxy != server)
                || (blob.script && blob.script_url != script)
                || (!blob.manual && manual_named)
                || (!blob.script && script_named);
            if conflict {
                return closed(Reason::Conflict);
            }
            if blob.script {
                return closed(if script_named {
                    Reason::Pac
                } else {
                    Reason::Unreadable
                });
            }
            if blob.manual {
                return through_server(server, notes, from);
            }
            // The record only adds readings: a manual proxy that is switched on and names no server
            // is unreadable beside it as it is without it, never direct.
            if enabled && is_blank(server) {
                return closed(Reason::Unreadable);
            }
            Followed::Direct(notes, from)
        }
        Blob::Absent | Blob::Unrecognised => {
            if script_named {
                return closed(Reason::Pac);
            }
            if enabled {
                return through_server(server, notes, from);
            }
            if matches!(blob, Blob::Unrecognised) {
                return closed(Reason::Unreadable);
            }
            Followed::Direct(notes, from)
        }
    }
}

/// A number setting as on or off: any value but zero is on, so that a value that is not 1 never
/// reads as a proxy switched off. `None` when the value has another type.
fn number_of(setting: &Setting<u32>) -> Option<bool> {
    match setting {
        Setting::Absent => Some(false),
        Setting::Set(number) => Some(*number != 0),
        Setting::WrongType => None,
    }
}

/// A text setting, empty when it is absent. `None` when the value has another type.
fn text_of(setting: &Setting<String>) -> Option<&str> {
    match setting {
        Setting::Absent => Some(""),
        Setting::Set(text) => Some(text),
        Setting::WrongType => None,
    }
}

fn is_blank(text: &str) -> bool {
    text.trim().is_empty()
}

/// The text in the bytes of a registry string: little-endian UTF-16 code units, with the NULs that
/// end it removed. An error for an odd number of bytes, before any conversion: a last byte alone is
/// no code unit, and a reading that drops it turns a one-byte value into an empty string, which
/// names nothing, so the read that holds it is unreadable. Code units that are not valid UTF-16 are
/// a value of the wrong type.
#[cfg(any(windows, test))]
pub(super) fn registry_text(bytes: &[u8]) -> Result<Setting<String>, ()> {
    if !bytes.len().is_multiple_of(2) {
        return Err(());
    }
    let mut units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    while units.last() == Some(&0) {
        units.pop();
    }
    Ok(String::from_utf16(&units).map_or(Setting::WrongType, Setting::Set))
}

/// The route a `ProxyServer` value gives with the manual reading on: an empty value is unreadable.
fn through_server(server: &str, notes: Notes, from: Source) -> Followed {
    let closed = |reason| Followed::Closed(Closed { reason, from });
    if is_blank(server) {
        return closed(Reason::Unreadable);
    }
    match for_https(server) {
        Chosen::Proxy(proxy) => Followed::Through(proxy, notes, from),
        Chosen::Direct => Followed::Direct(notes, from),
        Chosen::Refused(reason) => closed(reason),
    }
}

/// What the `ProxyServer` value names for https requests.
enum Chosen {
    Proxy(ProxyUrl),
    Direct,
    Refused(Reason),
}

/// What a `ProxyServer` value names for https. One entry that names no scheme applies to every
/// scheme; a list is `scheme=entry` pairs, the scheme read without regard to case, apart by a
/// semicolon or white space. The `https` entry wins; without one, a lone entry; without one, a
/// `socks` entry (which WinINET sends https through) is a SOCKS refusal; a list of other schemes
/// is direct. A bare entry beside others, and two `https` entries, are not an address this host can
/// use.
fn for_https(server: &str) -> Chosen {
    let mut https = None;
    let mut socks = false;
    let mut bare = Vec::new();
    let mut entries = 0_usize;
    for entry in server
        .split(|character: char| character == ';' || character.is_whitespace())
        .filter(|entry| !entry.is_empty())
    {
        entries += 1;
        match scheme_and_entry(entry) {
            Some((scheme, value)) if scheme.eq_ignore_ascii_case("https") => {
                if https.replace(value).is_some() {
                    return Chosen::Refused(Reason::Address);
                }
            }
            Some((scheme, _)) if scheme.eq_ignore_ascii_case("socks") => socks = true,
            Some(_) => {}
            None => bare.push(entry),
        }
    }
    if entries == 0 {
        // Only separators: an empty value.
        return Chosen::Refused(Reason::Unreadable);
    }
    if let Some(value) = https {
        return entry_proxy(value);
    }
    match (bare.as_slice(), entries) {
        ([entry], 1) => return entry_proxy(entry),
        ([], _) => {}
        _ => return Chosen::Refused(Reason::Address),
    }
    if socks {
        Chosen::Refused(Reason::Socks)
    } else {
        Chosen::Direct
    }
}

/// The scheme and the entry of a `scheme=entry` pair, when it is one.
fn scheme_and_entry(entry: &str) -> Option<(&str, &str)> {
    let (scheme, value) = entry.split_once('=')?;
    (!scheme.is_empty()
        && scheme
            .chars()
            .all(|character| character.is_ascii_alphabetic()))
    .then_some((scheme, value))
}

/// The proxy one entry names: `host`, `host:port`, `http://host:port` or `https://host:port`, an
/// IPv6 literal bracketed. A bare entry or an `http://` entry with no port takes 80, as WinINET
/// does. An `https://` entry is a proxy reached over TLS and must name its port, which WinINET's
/// default for it does not show here. User information is a credentials refusal, found before
/// anything else is decided about the entry.
fn entry_proxy(entry: &str) -> Chosen {
    if entry.contains('@') {
        return Chosen::Refused(Reason::Credentials);
    }
    let (scheme, rest) = match entry.split_once("://") {
        Some((scheme, rest)) => (scheme.to_ascii_lowercase(), rest),
        None => ("http".to_owned(), entry),
    };
    if scheme != "http" && scheme != "https" {
        return Chosen::Refused(Reason::Address);
    }
    let Some((host, port)) = host_and_port(rest) else {
        return Chosen::Refused(Reason::Address);
    };
    let port = match port {
        Some(digits) => match digits.parse::<u16>() {
            Ok(port) if port != 0 && digits.bytes().all(|byte| byte.is_ascii_digit()) => port,
            _ => return Chosen::Refused(Reason::Address),
        },
        None if scheme == "http" => 80,
        None => return Chosen::Refused(Reason::Address),
    };
    match format!("{scheme}://{host}:{port}").parse::<ProxyUrl>() {
        Ok(proxy) => Chosen::Proxy(proxy),
        Err(ProxyUrlError::Credentials) => Chosen::Refused(Reason::Credentials),
        Err(_) => Chosen::Refused(Reason::Address),
    }
}

/// The host (an IPv6 literal bracketed) and the port, when there is one, of `host`, `host:port`
/// or `[v6]:port`. An unbracketed host with more than one colon is not an address.
fn host_and_port(text: &str) -> Option<(String, Option<&str>)> {
    let (host, port) = if let Some(inner) = text.strip_prefix('[') {
        let (address, after) = inner.split_once(']')?;
        let port = match after {
            "" => None,
            after => Some(after.strip_prefix(':')?),
        };
        (format!("[{address}]"), port)
    } else {
        match text.matches(':').count() {
            0 => (text.to_owned(), None),
            1 => {
                let (host, port) = text.split_once(':')?;
                (host.to_owned(), Some(port))
            }
            _ => return None,
        }
    };
    (!host.is_empty() && host != "[]").then_some((host, port))
}

#[cfg(test)]
mod tests {
    use super::super::windows_goldens::{self, State};
    use super::super::{Raw, Reading, route_of};
    use super::*;
    use kr_protocol::hostinfo::configuration::NetworkSelection;
    use kr_protocol::scalars::Nullable;

    fn following() -> NetworkSelection {
        NetworkSelection {
            platform_proxy: Nullable::some(true),
            ..NetworkSelection::default()
        }
    }

    fn route(settings: WindowsSettings) -> Followed {
        route_of(&following(), &Reading::Read(Raw::Windows(settings)))
    }

    fn set(text: &str) -> Setting<String> {
        Setting::Set(text.to_owned())
    }

    /// The plain values of a machine whose manual proxy is switched on.
    fn manual(server: &str) -> WindowsSettings {
        WindowsSettings {
            proxy_enable: Setting::Set(1),
            proxy_server: set(server),
            ..WindowsSettings::default()
        }
    }

    fn through(settings: WindowsSettings) -> String {
        match route(settings) {
            Followed::Through(proxy, _, _) => proxy.to_string(),
            other => panic!("expected a proxy: {other:?}"),
        }
    }

    fn refused(settings: WindowsSettings) -> Reason {
        match route(settings) {
            Followed::Closed(closed) => closed.reason,
            other => panic!("expected a closed route: {other:?}"),
        }
    }

    /// The layout the build holds.
    const HELD: BlobLayout = LAYOUTS[0];

    fn blob(version: u32, flags: u32, proxy: &str, bypass: &str, script: &str) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&version.to_le_bytes());
        bytes.extend_from_slice(&7_u32.to_le_bytes());
        bytes.extend_from_slice(&flags.to_le_bytes());
        for text in [proxy, bypass, script] {
            bytes.extend_from_slice(&u32::try_from(text.len()).expect("short").to_le_bytes());
            bytes.extend_from_slice(text.as_bytes());
        }
        bytes
    }

    fn with_blob(plain: WindowsSettings, bytes: Vec<u8>) -> WindowsSettings {
        WindowsSettings {
            connections_blob: Setting::Set(bytes),
            ..plain
        }
    }

    /// The route for the given layout, whether or not the build holds it.
    fn route_recognising(settings: &WindowsSettings, layout: BlobLayout) -> Followed {
        interpret_with(settings, &[layout])
    }

    fn reason_recognising(settings: &WindowsSettings, layout: BlobLayout) -> Reason {
        match route_recognising(settings, layout) {
            Followed::Closed(closed) => closed.reason,
            other => panic!("expected a closed route: {other:?}"),
        }
    }

    /// KR-REQ-10.02: every form of `ProxyServer`. One entry applies to every scheme; a list names a
    /// scheme for each entry, read without regard to case; the https entry wins; a SOCKS entry
    /// without one is a refusal; a list of other schemes is direct. The fixtures are written from
    /// the forms WinINET documents, not captured.
    #[test]
    fn a_proxy_server_value_names_its_https_proxy_in_each_documented_form() {
        for (value, expected) in [
            ("proxy.example.com:8080", "http://proxy.example.com:8080/"),
            // No port: 80, as WinINET takes it, which a URL does not print.
            ("proxy.example.com", "http://proxy.example.com/"),
            (
                "http://proxy.example.com:8080",
                "http://proxy.example.com:8080/",
            ),
            ("http://proxy.example.com", "http://proxy.example.com/"),
            (
                "https://proxy.example.com:8443",
                "https://proxy.example.com:8443/",
            ),
            (
                "http=a.example.com:80;https=b.example.com:81",
                "http://b.example.com:81/",
            ),
            ("https=https://b.example.com:443", "https://b.example.com/"),
            ("HTTPS=b.example.com:81", "http://b.example.com:81/"),
            (
                "http=a.example.com:80;Https=b.example.com",
                "http://b.example.com/",
            ),
            (
                "http=a.example.com:80 https=b.example.com:81",
                "http://b.example.com:81/",
            ),
            ("[fe80::1]:3128", "http://[fe80::1]:3128/"),
            ("https=[fe80::1]:3128", "http://[fe80::1]:3128/"),
        ] {
            assert_eq!(through(manual(value)), expected, "{value}");
        }
        assert_eq!(
            refused(manual("http=a.example.com:80;socks=s.example.com:1080")),
            Reason::Socks
        );
        assert_eq!(refused(manual("SOCKS=s.example.com:1080")), Reason::Socks);
        // The https entry beats a SOCKS one.
        assert_eq!(
            through(manual("socks=s.example.com:1080;https=b.example.com:81")),
            "http://b.example.com:81/"
        );
        // A list that names no https and no SOCKS entry reaches https directly.
        for value in ["http=a.example.com:80", "http=a:80;ftp=f:21"] {
            assert!(
                matches!(route(manual(value)), Followed::Direct(..)),
                "{value}"
            );
        }
    }

    /// KR-REQ-10.02: an entry that is not an address this host can use closes the route for the
    /// address, and one that carries user information for the credential, whichever form it is in.
    #[test]
    fn an_entry_that_is_not_a_usable_address_closes_the_route() {
        for (value, reason) in [
            // An https entry must name its port: WinINET's own for it is not shown here.
            ("https=https://b.example.com", Reason::Address),
            ("https://b.example.com", Reason::Address),
            // More than one colon without brackets.
            ("fe80::1", Reason::Address),
            ("fe80::1:3128", Reason::Address),
            ("https=fe80::1:3128", Reason::Address),
            ("[fe80::1", Reason::Address),
            ("[]:80", Reason::Address),
            (":8080", Reason::Address),
            ("proxy.example.com:", Reason::Address),
            ("proxy.example.com:0", Reason::Address),
            ("proxy.example.com:70000", Reason::Address),
            ("proxy.example.com:+80", Reason::Address),
            ("proxy.example.com:80/path", Reason::Address),
            ("proxy.example.com/path", Reason::Address),
            ("socks5://proxy.example.com:1080", Reason::Address),
            ("https=", Reason::Address),
            // Two https entries, and a bare entry beside others: which one applies is not shown.
            (
                "https=a.example.com:80;https=b.example.com:81",
                Reason::Address,
            ),
            ("a.example.com:80;ftp=f.example.com:21", Reason::Address),
            ("a.example.com:80;b.example.com:81", Reason::Address),
            // User information, with a password and without, in a bare entry and a pair.
            ("user:secret@proxy.example.com:8080", Reason::Credentials),
            ("user@proxy.example.com:80", Reason::Credentials),
            ("user@proxy.example.com", Reason::Credentials),
            ("https=user:secret@b.example.com:81", Reason::Credentials),
            (
                "http://user:secret@proxy.example.com:8080",
                Reason::Credentials,
            ),
            ("https://user@proxy.example.com:8443", Reason::Credentials),
        ] {
            assert_eq!(refused(manual(value)), reason, "{value}");
        }
    }

    /// KR-REQ-10.02: a value of the wrong type, and a manual reading with no server, are not
    /// followed and not direct. A value that is switched off names nothing, whatever it still holds.
    #[test]
    fn a_value_of_the_wrong_type_or_an_empty_server_is_unreadable() {
        for settings in [
            WindowsSettings {
                proxy_enable: Setting::WrongType,
                ..manual("proxy.example.com:8080")
            },
            WindowsSettings {
                proxy_server: Setting::WrongType,
                ..manual("proxy.example.com:8080")
            },
            WindowsSettings {
                auto_config_url: Setting::WrongType,
                ..WindowsSettings::default()
            },
            manual(""),
            manual("  "),
            WindowsSettings {
                proxy_enable: Setting::Set(1),
                ..WindowsSettings::default()
            },
            // Only separators: no entry.
            manual(" ; ;"),
        ] {
            assert_eq!(refused(settings), Reason::Unreadable);
        }
        for settings in [
            WindowsSettings {
                proxy_enable: Setting::Set(0),
                ..manual("proxy.example.com:8080")
            },
            WindowsSettings::default(),
            WindowsSettings {
                proxy_server: set("proxy.example.com:8080"),
                ..WindowsSettings::default()
            },
        ] {
            assert!(matches!(route(settings), Followed::Direct(..)));
        }
        // Any number but zero is on: a value that is not 1 never reads as switched off.
        assert_eq!(
            through(WindowsSettings {
                proxy_enable: Setting::Set(2),
                ..manual("proxy.example.com:8080")
            }),
            "http://proxy.example.com:8080/"
        );
    }

    /// KR-REQ-10.02: a manual proxy that is switched on and names no server is unreadable, and the
    /// connection record, which only adds readings, does not turn that into direct: beside each
    /// captured state whose manual flag is off, `ProxyEnable` on with the server absent, empty or
    /// blank closes the route as unreadable.
    #[test]
    fn a_manual_proxy_switched_on_with_no_server_is_unreadable_whatever_the_record_says() {
        for name in ["none", "manual-off-after-on", "pac-off-after-on"] {
            for (what, server) in [
                ("absent", Setting::Absent),
                ("empty", set("")),
                ("blank", set("  ")),
            ] {
                let mut settings = captured(name).settings();
                settings.proxy_enable = Setting::Set(1);
                settings.proxy_server = server;
                let followed = route(settings);
                assert!(
                    matches!(
                        &followed,
                        Followed::Closed(closed) if closed.reason == Reason::Unreadable
                    ),
                    "{name} with ProxyEnable on and the server {what}: {followed:?}"
                );
            }
        }
    }

    /// KR-REQ-10.02: the bytes of a registry string are text only as whole UTF-16 code units. A
    /// string of an odd number of bytes is an error before any conversion, for every string value
    /// the reader takes, so that a one-byte value is never read as an empty string, which names
    /// nothing, and the whole read is unreadable; code units that are not valid UTF-16 are a value
    /// of the wrong type, as they were.
    #[test]
    fn a_registry_string_of_an_odd_number_of_bytes_is_refused() {
        let set = |text: &str| Ok(Setting::Set(text.to_owned()));
        assert!(registry_text(b"") == set(""));
        assert!(registry_text(&[0, 0]) == set(""));
        assert!(registry_text(&[0x61, 0, 0, 0]) == set("a"));
        assert!(registry_text(&[0x61, 0, 0x62, 0]) == set("ab"));
        // Two bytes of text, then the NULs that end it, a pair of them or more.
        assert!(registry_text(&[0x61, 0, 0, 0, 0, 0]) == set("a"));
        for bytes in [
            &[0x61_u8][..],
            &[0x00],
            &[0x61, 0, 0],
            &[0x61, 0, 0x62],
            &[0x61, 0, 0, 0, 0x01],
        ] {
            assert!(registry_text(bytes) == Err(()), "{bytes:?}");
        }
        // A lone surrogate is a value of the wrong type, not an error of the read.
        assert!(registry_text(&[0x00, 0xd8]) == Ok(Setting::WrongType));
        assert!(registry_text(&[0x00, 0xd8, 0x61, 0]) == Ok(Setting::WrongType));
    }

    /// KR-REQ-10.02: a script address is set whatever else is, and an empty one is not.
    #[test]
    fn a_script_address_closes_the_route_whatever_else_is_set() {
        for settings in [
            WindowsSettings {
                auto_config_url: set("http://config.example.com/proxy.pac"),
                ..WindowsSettings::default()
            },
            WindowsSettings {
                auto_config_url: set("http://config.example.com/proxy.pac"),
                ..manual("proxy.example.com:8080")
            },
        ] {
            assert_eq!(refused(settings), Reason::Pac);
        }
        assert!(matches!(
            route(WindowsSettings {
                auto_config_url: set(""),
                ..WindowsSettings::default()
            }),
            Followed::Direct(..)
        ));
    }

    /// The captured state called `name`.
    fn captured(name: &str) -> State {
        windows_goldens::all()
            .into_iter()
            .find(|state| state.name == name)
            .expect("a captured state")
    }

    /// KR-REQ-10.02: each state that Windows was made to hold gives the route it names, through
    /// the layout the build holds, and the notes the settings carry. The two states that follow a
    /// switch-off are the stale ones: Windows leaves the proxy in `ProxyServer` and in the blob, and
    /// the script address in the blob, with their flags off, and a stale string is no setting.
    #[test]
    fn each_captured_state_gives_the_route_it_names() {
        for state in windows_goldens::all() {
            let followed = route(state.settings());
            assert!(state.route.is(&followed), "{}: {followed:?}", state.name);
            if let Followed::Through(_, notes, from) | Followed::Direct(notes, from) = followed {
                assert_eq!(from, Source::WindowsUser, "{}", state.name);
                // Automatic discovery is unknown: no capture shows its bit.
                let expected = Notes {
                    bypass_list: state.bypass_list,
                    discovery: false,
                };
                assert_eq!(notes, expected, "{}", state.name);
            }
        }
    }

    /// KR-REQ-10.02: the build holds the version of the blob that the captures show and no other:
    /// a blob of any other version says nothing, it never establishes direct and never changes what
    /// the plain values name.
    #[test]
    fn a_blob_of_a_version_no_capture_shows_says_nothing() {
        let none = captured("none");
        let whole = none.blob();
        // The captured blob itself is recognised: with no flag on and nothing named, direct.
        assert!(matches!(route(none.settings()), Followed::Direct(..)));
        let held = u32::from_le_bytes(whole[..4].try_into().expect("a version"));
        for version in [0, held - 1, held + 1, 0x28, 0x3c, 0x4c, 0x50, u32::MAX] {
            let mut bytes = whole.clone();
            bytes[..4].copy_from_slice(&version.to_le_bytes());
            // Nothing named: a recognised blob with no flag is direct; an unrecognised one leaves
            // the host unable to tell, and the route closes.
            let nothing = route(with_blob(none.settings(), bytes.clone()));
            assert!(
                matches!(&nothing, Followed::Closed(closed) if closed.reason == Reason::Unreadable),
                "{version:#x}: {nothing:?}"
            );
            // A proxy the plain values name is kept, and not read against a blob that says nothing.
            let named = route(with_blob(manual("proxy.example.com:8080"), bytes));
            assert!(
                matches!(&named, Followed::Through(proxy, ..) if proxy.to_string() == "http://proxy.example.com:8080/"),
                "{version:#x}: {named:?}"
            );
        }
    }

    /// KR-REQ-10.02: a blob of the held version that ends before its three strings do, or whose
    /// lengths run past its data, or whose text is not ASCII (the captures hold nothing else), says
    /// nothing.
    #[test]
    fn a_blob_cut_short_or_with_lengths_or_text_the_captures_do_not_show_says_nothing() {
        // In the state with nothing set the three strings are empty, so they end at byte 24 (and
        // zeros follow); every cut inside the version, the counter, the flags or a length is
        // short.
        let none = captured("none");
        let whole = none.blob();
        // With nothing named, a blob that says nothing closes the route as unreadable, and a blob
        // that was read would be direct.
        let says_nothing = |bytes: Vec<u8>, what: &str| {
            let followed = route(with_blob(none.settings(), bytes));
            assert!(
                matches!(&followed, Followed::Closed(closed) if closed.reason == Reason::Unreadable),
                "{what}: {followed:?}"
            );
        };
        for length in 0..24 {
            says_nothing(whole[..length].to_vec(), &format!("cut at {length}"));
        }
        // A length that runs past the data, in each of the three places.
        for at in [12, 16, 20] {
            let mut bytes = whole.clone();
            bytes[at..at + 4].copy_from_slice(&1_000_u32.to_le_bytes());
            says_nothing(bytes, &format!("length at {at}"));
        }
        // Every cut inside the strings of the manual state: the blob says nothing, and the plain
        // values' proxy stands. Bytes 12 to 42 hold the proxy, the bypass list and the script.
        let manual_state = captured("manual");
        let manual_blob = manual_state.blob();
        for length in 12..42 {
            let cut = with_blob(manual_state.settings(), manual_blob[..length].to_vec());
            assert!(
                matches!(route(cut), Followed::Through(..)),
                "cut at {length}"
            );
        }
        // Text outside ASCII, in each of the three strings, even where it is valid UTF-8.
        for texts in [("\u{e9}", "", ""), ("", "\u{e9}", ""), ("", "", "\u{e9}")] {
            says_nothing(
                blob(0x46, 0x01, texts.0, texts.1, texts.2),
                &format!("{texts:?}"),
            );
        }
    }

    /// KR-REQ-10.02: the bytes after the script address are not read. A blob that ends there, one
    /// whose bytes there are other than the zeros of the captures, and one that goes on for longer
    /// are each recognised by the version and the three strings, and give the route their state
    /// names.
    #[test]
    fn the_bytes_after_the_script_address_are_not_read() {
        for state in windows_goldens::all() {
            let whole = state.blob();
            // The captured blobs end in 32 bytes of zeros after the script address.
            let end = whole.len() - 32;
            let mut other = whole.clone();
            other[end..].fill(0xff);
            let mut longer = whole.clone();
            longer.extend_from_slice(&[7; 100]);
            for (what, bytes) in [
                ("ending at the script address", whole[..end].to_vec()),
                ("other bytes after it", other),
                ("more bytes after it", longer),
            ] {
                let mut settings = state.settings();
                settings.connections_blob = Setting::Set(bytes);
                let followed = route(settings);
                assert!(
                    state.route.is(&followed),
                    "{} with {what}: {followed:?}",
                    state.name
                );
            }
        }
    }

    /// KR-REQ-10.02: the flags are read by the two bits whose meaning the captures show, manual and
    /// script. A bit that no capture shows is not read, whichever bit it is: beside the word of each
    /// captured state (`0x09` beside the state with nothing set, `0x0b` beside the manual state, and
    /// the others) it changes neither the route nor the notes, it does not make the blob
    /// unrecognised, and it adds no note, so that automatic discovery stays unknown.
    #[test]
    fn a_flag_bit_no_capture_shows_is_not_read() {
        // Every bit but the manual and the script bit, so that the captured meaning is unchanged.
        for extra in [0x01_u32, 0x08, 0x09, 0x10, 0x100, 0x8000_0000, 0xffff_fff9] {
            for state in windows_goldens::all() {
                let mut bytes = state.blob();
                let flags = u32::from_le_bytes(bytes[8..12].try_into().expect("flags")) | extra;
                bytes[8..12].copy_from_slice(&flags.to_le_bytes());
                let followed = route(with_blob(state.settings(), bytes));
                assert!(
                    state.route.is(&followed),
                    "{} with the word {flags:#x}: {followed:?}",
                    state.name
                );
                if let Followed::Through(_, notes, _) | Followed::Direct(notes, _) = followed {
                    assert!(!notes.discovery, "{} with the word {flags:#x}", state.name);
                }
            }
        }
    }

    /// KR-REQ-10.02: a captured state changed in one place is a conflict, in each way the places
    /// can differ, and the stale-script rule stands: Windows deletes `AutoConfigURL` when a script
    /// is switched off (the capture after it holds no such value), so a script address beside a
    /// blob whose script flag is off was not left by Windows. A flag alone still adds a reading.
    #[test]
    fn a_captured_state_changed_in_one_place_is_a_conflict() {
        let change = |name: &str, edit: &dyn Fn(&mut WindowsSettings)| {
            let mut settings = captured(name).settings();
            edit(&mut settings);
            route(settings)
        };
        let conflict = |followed: Followed, what: &str| {
            assert!(
                matches!(&followed, Followed::Closed(closed) if closed.reason == Reason::Conflict),
                "{what}: {followed:?}"
            );
        };
        // The proxy switched on while the blob's manual flag is off.
        conflict(
            change("manual-off-after-on", &|settings| {
                settings.proxy_enable = Setting::Set(1);
            }),
            "ProxyEnable on, flag off",
        );
        // A script address while the blob's script flag is off (the stale-script rule).
        conflict(
            change("pac-off-after-on", &|settings| {
                settings.auto_config_url = set("http://127.0.0.1:9/proxy.pac");
            }),
            "AutoConfigURL beside a script flag that is off",
        );
        // The blob's own strings against the plain values.
        conflict(
            change("manual", &|settings| {
                settings.proxy_server = set("127.0.0.1:10");
            }),
            "ProxyServer differs from the blob's",
        );
        conflict(
            change("manual", &|settings| {
                settings.proxy_server = Setting::Absent;
            }),
            "ProxyServer absent, the blob's proxy named",
        );
        conflict(
            change("pac", &|settings| {
                settings.auto_config_url = set("http://127.0.0.1:9/other.pac");
            }),
            "AutoConfigURL differs from the blob's",
        );
        conflict(
            change("pac", &|settings| {
                settings.auto_config_url = Setting::Absent;
            }),
            "AutoConfigURL absent, the blob's script named",
        );
        // A conflict outranks the script refusal.
        conflict(
            change("manual-and-pac", &|settings| {
                settings.proxy_server = set("127.0.0.1:10");
            }),
            "both set, ProxyServer differs",
        );
        // The manual flag alone adds the manual reading that `ProxyEnable` does not.
        let followed = change("manual", &|settings| {
            settings.proxy_enable = Setting::Absent;
        });
        assert!(
            matches!(&followed, Followed::Through(proxy, ..) if proxy.to_string() == "http://127.0.0.1:9/"),
            "{followed:?}"
        );
    }

    /// KR-REQ-10.02: a blob that is absent leaves the plain values to decide, and an unrecognised
    /// one (the wrong type, short, a version the build holds nothing for, lengths that overrun the
    /// data) says nothing: it never establishes direct and never removes a proxy that the plain
    /// values name.
    #[test]
    fn an_absent_blob_leaves_the_plain_values_and_an_unrecognised_one_says_nothing() {
        // Absent: nothing named is direct.
        assert!(matches!(
            route(WindowsSettings::default()),
            Followed::Direct(..)
        ));
        // The unrecognised kinds, each read against the held layout, so that the reason it is not
        // recognised is its own.
        let overrun = {
            let mut bytes = blob(0x46, 0x01, "proxy.example.com:8080", "", "");
            // The proxy string's length now says more than the data holds.
            bytes[12..16].copy_from_slice(&1_000_u32.to_le_bytes());
            bytes
        };
        let not_utf8 = {
            let mut bytes = blob(0x46, 0x01, "proxy.example.com:8080", "", "");
            bytes[16] = 0xff;
            bytes
        };
        for bytes in [
            blob(0x47, 0x01, "", "", ""),
            vec![0x46, 0, 0],
            Vec::new(),
            overrun,
            not_utf8,
        ] {
            let settings = with_blob(WindowsSettings::default(), bytes.clone());
            assert_eq!(
                reason_recognising(&settings, HELD),
                Reason::Unreadable,
                "{bytes:?}"
            );
            let named = with_blob(manual("proxy.example.com:8080"), bytes);
            assert!(
                matches!(route_recognising(&named, HELD), Followed::Through(..)),
                "an unrecognised blob keeps the proxy the plain values name"
            );
        }
        let wrong_type = WindowsSettings {
            connections_blob: Setting::WrongType,
            ..WindowsSettings::default()
        };
        assert_eq!(refused(wrong_type.clone()), Reason::Unreadable);
        assert!(matches!(
            route(WindowsSettings {
                connections_blob: Setting::WrongType,
                ..manual("proxy.example.com:8080")
            }),
            Followed::Through(..)
        ));
        assert_eq!(
            refused(WindowsSettings {
                connections_blob: Setting::WrongType,
                auto_config_url: set("http://c.example.com/p.pac"),
                ..WindowsSettings::default()
            }),
            Reason::Pac
        );
    }

    /// KR-REQ-10.02: a blob of four bytes, the version alone, is not a record: it reads as an
    /// unreadable setting, and a proxy that the plain values name stays the route. The reader gives
    /// a value the bytes of its own query and no zero tail, so a value of four bytes is never read
    /// as the longer value of the same name that it replaced. That longer value's zeros after the
    /// version read as a record that names nothing, which is the route direct.
    #[test]
    fn a_blob_of_the_version_alone_is_not_a_record_and_has_no_zero_tail() {
        let version = 0x46_u32.to_le_bytes().to_vec();
        let alone = with_blob(WindowsSettings::default(), version.clone());
        let followed = route_recognising(&alone, HELD);
        assert!(
            matches!(&followed, Followed::Closed(closed) if closed.reason == Reason::Unreadable),
            "a blob of the version alone: {followed:?}"
        );
        let named = with_blob(manual("proxy.example.com:8080"), version.clone());
        assert!(matches!(
            route_recognising(&named, HELD),
            Followed::Through(..)
        ));
        // The version, the counter, the flags and the three lengths, all zero: an empty record.
        let mut tailed = version;
        tailed.resize(24, 0);
        let tailed = with_blob(WindowsSettings::default(), tailed);
        assert!(matches!(
            route_recognising(&tailed, HELD),
            Followed::Direct(..)
        ));
    }

    /// KR-REQ-10.02: a recognised blob adds its flags to the plain values and never removes what
    /// they name.
    #[test]
    fn a_recognised_blob_adds_its_flags_to_the_plain_values_and_removes_nothing() {
        let layout = HELD;
        let go = |settings: WindowsSettings| route_recognising(&settings, layout);

        // The manual flag on, the plain values agreeing: the proxy.
        let agreed = with_blob(
            manual("proxy.example.com:8080"),
            blob(0x46, 0x03, "proxy.example.com:8080", "<local>", ""),
        );
        assert!(
            matches!(go(agreed), Followed::Through(proxy, ..) if proxy.to_string() == "http://proxy.example.com:8080/")
        );
        // The flag adds a manual reading that `ProxyEnable` does not: the server is used.
        let flag_alone = with_blob(
            WindowsSettings {
                proxy_server: set("proxy.example.com:8080"),
                ..WindowsSettings::default()
            },
            blob(0x46, 0x02, "proxy.example.com:8080", "", ""),
        );
        assert!(matches!(go(flag_alone), Followed::Through(..)));
        // The manual flag on with no server anywhere: not readable.
        let no_server = with_blob(WindowsSettings::default(), blob(0x46, 0x02, "", "", ""));
        assert!(
            matches!(go(no_server), Followed::Closed(closed) if closed.reason == Reason::Unreadable)
        );
        // The script flag on: a script, with its address anywhere or nowhere.
        let script = with_blob(
            WindowsSettings {
                auto_config_url: set("http://c.example.com/p.pac"),
                ..WindowsSettings::default()
            },
            blob(0x46, 0x04, "", "", "http://c.example.com/p.pac"),
        );
        assert!(matches!(go(script), Followed::Closed(closed) if closed.reason == Reason::Pac));
        let no_script = with_blob(WindowsSettings::default(), blob(0x46, 0x04, "", "", ""));
        assert!(
            matches!(go(no_script), Followed::Closed(closed) if closed.reason == Reason::Unreadable)
        );
        // No flag and nothing named: direct.
        let none = with_blob(WindowsSettings::default(), blob(0x46, 0x01, "", "", ""));
        assert!(matches!(go(none), Followed::Direct(..)));
        // A string left in the blob with its flag off is the stale case, and is not compared.
        let stale_string = with_blob(
            manual("proxy.example.com:8080"),
            blob(
                0x46,
                0x02,
                "proxy.example.com:8080",
                "",
                "http://old.example.com/p.pac",
            ),
        );
        assert!(matches!(go(stale_string), Followed::Through(..)));
        let switched_off = with_blob(
            WindowsSettings {
                proxy_enable: Setting::Set(0),
                proxy_server: set("proxy.example.com:8080"),
                ..WindowsSettings::default()
            },
            blob(0x46, 0x01, "proxy.example.com:8080", "", ""),
        );
        assert!(matches!(go(switched_off), Followed::Direct(..)));
    }

    /// KR-REQ-10.02: a recognised blob and the plain values that disagree close the route as a
    /// conflict, in each way they can: a proxy or a script switched on in one place and off in the
    /// other, and an address that differs between two places.
    #[test]
    fn a_recognised_blob_that_disagrees_with_the_plain_values_is_a_conflict() {
        let layout = HELD;
        let conflict = |settings: WindowsSettings| {
            assert_eq!(reason_recognising(&settings, layout), Reason::Conflict);
        };
        // A proxy switched on in the plain values and off in the blob.
        conflict(with_blob(
            manual("proxy.example.com:8080"),
            blob(0x46, 0x01, "", "", ""),
        ));
        // A script address set in the plain values and its flag off in the blob.
        conflict(with_blob(
            WindowsSettings {
                auto_config_url: set("http://c.example.com/p.pac"),
                ..WindowsSettings::default()
            },
            blob(0x46, 0x01, "", "", ""),
        ));
        // The blob's own proxy string differs from `ProxyServer`, and its script from
        // `AutoConfigURL`.
        conflict(with_blob(
            manual("proxy.example.com:8080"),
            blob(0x46, 0x02, "other.example.com:8080", "", ""),
        ));
        conflict(with_blob(
            WindowsSettings {
                auto_config_url: set("http://c.example.com/p.pac"),
                ..WindowsSettings::default()
            },
            blob(0x46, 0x04, "", "", "http://other.example.com/p.pac"),
        ));
        // The same strings are no conflict (above), and a conflict outranks a script refusal.
        conflict(with_blob(
            WindowsSettings {
                auto_config_url: set("http://c.example.com/p.pac"),
                ..manual("proxy.example.com:8080")
            },
            blob(0x46, 0x04, "", "", "http://c.example.com/p.pac"),
        ));
    }

    /// KR-REQ-10.02: the notes. The bypass list is noted wherever `ProxyOverride` holds one, and
    /// automatic discovery is never noted: no capture shows its bit, so the bit is not read, whatever
    /// the flags of a recognised blob hold.
    #[test]
    fn the_bypass_list_is_noted_and_discovery_never() {
        let notes_of = |followed: Followed| match followed {
            Followed::Through(_, notes, _) | Followed::Direct(notes, _) => notes,
            other => panic!("expected an open route: {other:?}"),
        };
        let listed = WindowsSettings {
            proxy_override: set("<local>"),
            ..manual("proxy.example.com:8080")
        };
        assert_eq!(
            notes_of(route(listed.clone())),
            Notes {
                bypass_list: true,
                discovery: false
            }
        );
        assert!(
            !notes_of(route(WindowsSettings {
                proxy_override: set(""),
                ..manual("proxy.example.com:8080")
            }))
            .bypass_list
        );
        assert!(
            notes_of(route(WindowsSettings {
                proxy_override: Setting::WrongType,
                ..manual("proxy.example.com:8080")
            }))
            .bypass_list
        );
        // The bit that widely reported notes give to automatic discovery, in a blob the held layout
        // recognises: it is not read, so no note is shown.
        let detecting = with_blob(WindowsSettings::default(), blob(0x46, 0x09, "", "", ""));
        assert!(!notes_of(route_recognising(&detecting, HELD)).discovery);
        // The same through the layouts the build holds.
        assert!(
            !notes_of(route(with_blob(
                manual("p:80"),
                blob(0x46, 0x0b, "p:80", "", "")
            )))
            .discovery
        );
    }

    /// KR-REQ-10.02: the settings are the user's, or the machine's where the policy says so, and
    /// every sentence names which.
    #[test]
    fn the_settings_are_named_for_the_user_or_for_the_machine() {
        let user = manual("proxy.example.com:8080");
        let machine = WindowsSettings {
            per_machine: true,
            ..user.clone()
        };
        assert!(matches!(
            route(user.clone()),
            Followed::Through(_, _, Source::WindowsUser)
        ));
        assert!(matches!(
            route(machine.clone()),
            Followed::Through(_, _, Source::WindowsMachine)
        ));
        assert_eq!(
            Source::WindowsUser.label(),
            "this user's Windows proxy settings"
        );
        assert_eq!(
            Source::WindowsMachine.label(),
            "this machine's Windows proxy settings"
        );
        for per_machine in [false, true] {
            let closed = |settings: WindowsSettings| match route(settings) {
                Followed::Closed(closed) => closed,
                other => panic!("expected a closed route: {other:?}"),
            };
            let from = if per_machine {
                Source::WindowsMachine
            } else {
                Source::WindowsUser
            };
            for settings in [
                WindowsSettings {
                    per_machine,
                    auto_config_url: set("http://c.example.com/p.pac"),
                    ..WindowsSettings::default()
                },
                WindowsSettings {
                    per_machine,
                    proxy_enable: Setting::WrongType,
                    ..WindowsSettings::default()
                },
            ] {
                let closed = closed(settings);
                assert_eq!(closed.from, from);
                assert!(closed.sentence().contains(from.label()));
            }
        }
    }

    /// The data holds what a person set, so none of it prints.
    #[test]
    fn the_settings_print_no_field() {
        let settings = manual("user:secret@proxy.example.com:8080");
        assert_eq!(format!("{settings:?}"), "WindowsSettings");
        assert_eq!(
            format!("{:?}", Reading::Read(Raw::Windows(settings))),
            "Reading"
        );
    }
}
