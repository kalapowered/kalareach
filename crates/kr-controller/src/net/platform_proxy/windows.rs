//! A Windows user's Internet settings, read from the registry.
//!
//! The reader asks for a fixed list of values and copies what it finds into plain data
//! ([`WindowsSettings`]), which [`super::route_of`] interprets in the same code on every platform.
//! The hive and the path of every key are parameters ([`Locations`]), so that a test reads a
//! scratch key through the same code that reads the machine's own.
//!
//! A key or value that does not exist is absent. Any other error, access denied included, makes
//! the whole read unreadable: the host then cannot say what the machine sets, and its route closes.
//! WinINET's proxy password is kept in the Credential Manager, never in these values, and is not
//! read.

mod query;

use windows_registry::{CURRENT_USER, Key, LOCAL_MACHINE, Type};

use self::query::{Failure, Queried, failure, query};
use super::windows_settings::registry_text;
use super::{PlatformSettings, Raw, Reading, Setting, Source, WindowsSettings};

/// The Internet settings of a user and, below it, the connection settings.
const USER_SETTINGS: &str = r"Software\Microsoft\Windows\CurrentVersion\Internet Settings";

/// The policy that says whether the settings are the user's or the machine's.
const POLICY: &str = r"SOFTWARE\Policies\Microsoft\Windows\CurrentVersion\Internet Settings";

/// The Internet settings of a machine, read when the policy makes them per machine.
const MACHINE_SETTINGS: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Internet Settings";

/// The subkey that holds the connection settings.
const CONNECTIONS: &str = "Connections";

/// The longest value, in bytes, that is read as a setting. A longer value reads as an unreadable
/// setting: what a person sets here is a few lines. Every value is read with one query into a
/// buffer of this size, so a value is never held in memory at the size the registry reports.
const VALUE_LIMIT: usize = 64 * 1024;

/// A registry root.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hive {
    /// `HKEY_CURRENT_USER`.
    CurrentUser,
    /// `HKEY_LOCAL_MACHINE`.
    LocalMachine,
}

/// A key: a root and the path below it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    /// The root.
    pub hive: Hive,
    /// The path below the root.
    pub path: String,
}

/// Where the reader looks: the user's settings, the policy that may make the settings the
/// machine's, and the machine's settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Locations {
    /// The user's Internet settings.
    pub user: Place,
    /// The key that holds `ProxySettingsPerUser`.
    pub policy: Place,
    /// The machine's Internet settings.
    pub machine: Place,
}

impl Locations {
    /// The keys of the machine this daemon runs on.
    #[must_use]
    pub fn of_this_machine() -> Self {
        let place = |hive, path: &str| Place {
            hive,
            path: path.to_owned(),
        };
        Self {
            user: place(Hive::CurrentUser, USER_SETTINGS),
            policy: place(Hive::LocalMachine, POLICY),
            machine: place(Hive::LocalMachine, MACHINE_SETTINGS),
        }
    }
}

/// The settings of the registry at `locations`.
#[derive(Clone, Debug)]
pub struct Registry {
    locations: Locations,
}

impl Registry {
    /// A reader of the keys at `locations`.
    #[must_use]
    pub const fn at(locations: Locations) -> Self {
        Self { locations }
    }
}

impl PlatformSettings for Registry {
    fn read(&self) -> Reading {
        Reading::Read(read(&self.locations))
    }
}

/// Reads the settings at `locations`: the machine's where the policy `ProxySettingsPerUser` is 0,
/// the user's otherwise.
pub(super) fn read(locations: &Locations) -> Raw {
    let unreadable = |per_machine| {
        Raw::Unreadable(if per_machine {
            Source::WindowsMachine
        } else {
            Source::WindowsUser
        })
    };
    // A policy that cannot be read is the machine's setting that fails, not the user's.
    // The one buffer every value is read into, one after the other.
    let mut buffer = [0; VALUE_LIMIT];
    let Ok(per_machine) = per_machine(&locations.policy, &mut buffer) else {
        return unreadable(true);
    };
    let place = if per_machine {
        &locations.machine
    } else {
        &locations.user
    };
    settings(place, per_machine, &mut buffer)
        .map_or_else(|()| unreadable(per_machine), Raw::Windows)
}

/// Whether the policy makes the settings the machine's: `ProxySettingsPerUser` is 0. Absent, or any
/// other number, leaves them the user's.
fn per_machine(policy: &Place, buffer: &mut [u8; VALUE_LIMIT]) -> Result<bool, ()> {
    let key = open(policy)?;
    Ok(
        match number(key.as_ref(), "ProxySettingsPerUser", buffer)? {
            Setting::Set(number) => number == 0,
            Setting::Absent => false,
            // A policy that cannot be told is not read as leaving the settings the user's.
            Setting::WrongType => return Err(()),
        },
    )
}

fn settings(
    place: &Place,
    per_machine: bool,
    buffer: &mut [u8; VALUE_LIMIT],
) -> Result<WindowsSettings, ()> {
    let key = open(place)?;
    let connections = match &key {
        Some(key) => open_below(key, CONNECTIONS)?,
        None => None,
    };
    Ok(WindowsSettings {
        per_machine,
        proxy_enable: number(key.as_ref(), "ProxyEnable", buffer)?,
        proxy_server: text(key.as_ref(), "ProxyServer", buffer)?,
        proxy_override: text(key.as_ref(), "ProxyOverride", buffer)?,
        auto_config_url: text(key.as_ref(), "AutoConfigURL", buffer)?,
        connections_blob: bytes(connections.as_ref(), "DefaultConnectionSettings", buffer)?,
    })
}

/// Opens the key at `place` for reading: `None` when it does not exist.
fn open(place: &Place) -> Result<Option<Key>, ()> {
    let root = match place.hive {
        Hive::CurrentUser => CURRENT_USER,
        Hive::LocalMachine => LOCAL_MACHINE,
    };
    found(root.open(&place.path))
}

/// Opens the subkey `name` of `key` for reading: `None` when it does not exist.
fn open_below(key: &Key, name: &str) -> Result<Option<Key>, ()> {
    found(key.open(name))
}

/// `None` for an error that says the key or the value does not exist, an error for any other.
fn found<T>(result: windows_registry::Result<T>) -> Result<Option<T>, ()> {
    match result {
        Ok(found) => Ok(Some(found)),
        Err(error) if failure(error.code().0) == Failure::Absent => Ok(None),
        Err(_) => Err(()),
    }
}

/// The value `name` of `key`, with the type and the bytes of its one query: `None` when it does
/// not exist, and an error for any other failure or for a value longer than [`VALUE_LIMIT`].
fn value<'a>(
    key: Option<&Key>,
    name: &str,
    buffer: &'a mut [u8; VALUE_LIMIT],
) -> Result<Option<(Type, &'a [u8])>, ()> {
    let Some(key) = key else {
        return Ok(None);
    };
    match query(key, name, buffer) {
        Queried::Held(kind, bytes) => Ok(Some((kind, bytes))),
        Queried::Absent => Ok(None),
        Queried::Over | Queried::Refused | Queried::Failed => Err(()),
    }
}

/// A number: of the number type and of four bytes, and no other.
fn number(
    key: Option<&Key>,
    name: &str,
    buffer: &mut [u8; VALUE_LIMIT],
) -> Result<Setting<u32>, ()> {
    Ok(match value(key, name, buffer)? {
        None => Setting::Absent,
        Some((Type::U32, bytes)) => <[u8; 4]>::try_from(bytes)
            .map_or(Setting::WrongType, |bytes| {
                Setting::Set(u32::from_le_bytes(bytes))
            }),
        Some(_) => Setting::WrongType,
    })
}

fn text(
    key: Option<&Key>,
    name: &str,
    buffer: &mut [u8; VALUE_LIMIT],
) -> Result<Setting<String>, ()> {
    Ok(match value(key, name, buffer)? {
        None => Setting::Absent,
        Some((Type::String | Type::ExpandString, bytes)) => registry_text(bytes)?,
        Some(_) => Setting::WrongType,
    })
}

fn bytes(
    key: Option<&Key>,
    name: &str,
    buffer: &mut [u8; VALUE_LIMIT],
) -> Result<Setting<Vec<u8>>, ()> {
    Ok(match value(key, name, buffer)? {
        None => Setting::Absent,
        Some((Type::Bytes, bytes)) => Setting::Set(bytes.to_vec()),
        Some(_) => Setting::WrongType,
    })
}

#[cfg(test)]
mod tests {
    use super::super::windows_goldens::{self, State};
    use super::super::{Followed, Reason, route_of};
    use super::*;
    use kr_protocol::hostinfo::configuration::NetworkSelection;
    use kr_protocol::scalars::Nullable;

    /// A scratch key under `HKCU\Software\KalaReachTests\<unique id>`, removed with its subkeys
    /// when the guard is dropped, whatever the case did. It is the only thing a case here writes.
    struct Scratch {
        path: String,
    }

    impl Scratch {
        fn new() -> Self {
            static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            Self::at(format!(
                r"Software\KalaReachTests\{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ))
        }

        /// A scratch key at `path`, made empty: a key that a run killed before its guard was
        /// dropped left under the same name is removed first, so that a case starts from nothing.
        fn at(path: String) -> Self {
            if CURRENT_USER.open(&path).is_ok() {
                CURRENT_USER
                    .remove_tree(&path)
                    .expect("removes the key an earlier run left");
            }
            CURRENT_USER.create(&path).expect("a scratch key");
            Self { path }
        }

        /// The key `name` below the scratch key, created.
        fn key(&self, name: &str) -> Key {
            CURRENT_USER
                .create(format!(r"{}\{name}", self.path))
                .expect("a scratch subkey")
        }

        fn place(&self, name: &str) -> Place {
            Place {
                hive: Hive::CurrentUser,
                path: format!(r"{}\{name}", self.path),
            }
        }

        /// Three places of this scratch key standing for the user's settings, the policy and the
        /// machine's settings.
        fn locations(&self) -> Locations {
            Locations {
                user: self.place("user"),
                policy: self.place("policy"),
                machine: self.place("machine"),
            }
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = CURRENT_USER.remove_tree(&self.path);
        }
    }

    fn following() -> NetworkSelection {
        NetworkSelection {
            platform_proxy: Nullable::some(true),
            ..NetworkSelection::default()
        }
    }

    fn route(locations: &Locations) -> Followed {
        route_of(&following(), &Registry::at(locations.clone()).read())
    }

    /// KR-REQ-10.02: the reader gives the values of a key through the parameters it is given, each
    /// by its own name and type, and the interpretation of what it read is the one every platform
    /// shares: a manual proxy is the route, a script closes it, and a value of the wrong type is
    /// not followed.
    #[test]
    fn the_registry_gives_the_values_of_the_key_it_is_given() {
        let scratch = Scratch::new();
        let locations = scratch.locations();
        // No key at all: absent, and nothing named is direct.
        assert!(matches!(route(&locations), Followed::Direct(..)));

        let user = scratch.key("user");
        user.set_u32("ProxyEnable", 1).expect("sets");
        user.set_string("ProxyServer", "proxy.example.com:8080")
            .expect("sets");
        user.set_string("ProxyOverride", "<local>").expect("sets");
        // A key that holds the manual proxy's switch and its server reads as the plain values say,
        // whatever else the machine holds elsewhere.
        match route(&locations) {
            Followed::Through(proxy, notes, Source::WindowsUser) => {
                assert_eq!(proxy.to_string(), "http://proxy.example.com:8080/");
                assert!(notes.bypass_list);
            }
            other => panic!("expected the proxy: {other:?}"),
        }

        // Another name is not read: the value under a name the reader does not ask for is no proxy.
        user.remove_value("ProxyServer").expect("removes");
        user.set_string("ProxyServers", "proxy.example.com:8080")
            .expect("sets");
        assert!(matches!(
            route(&locations),
            Followed::Closed(closed) if closed.reason == Reason::Unreadable
        ));

        // A script closes the route.
        user.set_string("AutoConfigURL", "http://config.example.com/proxy.pac")
            .expect("sets");
        assert!(matches!(
            route(&locations),
            Followed::Closed(closed) if closed.reason == Reason::Pac
        ));
        user.remove_value("AutoConfigURL").expect("removes");

        // A value of the wrong type is not followed and not direct.
        user.set_string("ProxyEnable", "1").expect("sets");
        assert!(matches!(
            route(&locations),
            Followed::Closed(closed) if closed.reason == Reason::Unreadable
        ));
        user.set_u32("ProxyEnable", 0).expect("sets");
        assert!(matches!(route(&locations), Followed::Direct(..)));
    }

    /// Writes every value of a captured state into the scratch key's user settings, each with the
    /// registry type and the bytes that Windows kept: the values of the settings key itself, and
    /// those of its `Connections` subkey.
    fn write_captured(scratch: &Scratch, state: &State) {
        let user = scratch.key("user");
        let connections = scratch.key(r"user\Connections");
        for value in &state.values {
            let Some((kind, bytes)) = &value.held else {
                continue;
            };
            let key = if value.subkey.is_empty() {
                &user
            } else {
                &connections
            };
            key.set_bytes(&value.name, Type::from(*kind), bytes)
                .expect("sets");
        }
    }

    /// KR-REQ-10.02: a key that holds the values of a captured state, with the types and bytes
    /// Windows kept, reads as the same plain data the fixtures give, and so as the route the state
    /// names. The blob is read from `Connections\DefaultConnectionSettings`: the manual state with
    /// `ProxyEnable` removed still gives its proxy, by the blob's manual flag, and the script
    /// state with `AutoConfigURL` removed is a conflict with the blob's own script address.
    #[test]
    fn a_key_holding_a_captured_state_gives_the_route_the_state_names() {
        for state in windows_goldens::all() {
            let scratch = Scratch::new();
            write_captured(&scratch, &state);
            let locations = scratch.locations();
            let Raw::Windows(settings) = read(&locations) else {
                panic!("{}: the key was not read", state.name);
            };
            assert!(settings == state.settings(), "{}", state.name);
            let followed = route(&locations);
            assert!(state.route.is(&followed), "{}: {followed:?}", state.name);
        }
        let states = windows_goldens::all();
        let manual = &states[0];
        let scratch = Scratch::new();
        write_captured(&scratch, manual);
        scratch
            .key("user")
            .remove_value("ProxyEnable")
            .expect("removes");
        assert!(matches!(
            route(&scratch.locations()),
            Followed::Through(proxy, ..) if proxy.to_string() == "http://127.0.0.1:9/"
        ));
        let script = &states[2];
        let scratch = Scratch::new();
        write_captured(&scratch, script);
        scratch
            .key("user")
            .remove_value("AutoConfigURL")
            .expect("removes");
        assert!(matches!(
            route(&scratch.locations()),
            Followed::Closed(closed) if closed.reason == Reason::Conflict
        ));
    }

    /// KR-REQ-10.02: a blob in the connection settings is read as bytes. One too short for the
    /// layout the build holds says nothing: it never establishes direct, and it leaves what the
    /// plain values name.
    #[test]
    fn the_connection_settings_blob_is_read_and_says_nothing() {
        let scratch = Scratch::new();
        let locations = scratch.locations();
        let user = scratch.key("user");
        let connections = scratch.key(r"user\Connections");
        connections
            .set_bytes(
                "DefaultConnectionSettings",
                Type::Bytes,
                &[0x46, 0, 0, 0, 7, 0],
            )
            .expect("sets");
        assert!(matches!(
            route(&locations),
            Followed::Closed(closed) if closed.reason == Reason::Unreadable
        ));
        user.set_u32("ProxyEnable", 1).expect("sets");
        user.set_string("ProxyServer", "proxy.example.com:8080")
            .expect("sets");
        assert!(matches!(route(&locations), Followed::Through(..)));
        // A blob of another type is an unrecognised blob, not an unreadable key.
        connections
            .set_string("DefaultConnectionSettings", "text")
            .expect("sets");
        assert!(matches!(route(&locations), Followed::Through(..)));
    }

    /// KR-REQ-10.02: a string value of an odd number of bytes is an error before any conversion,
    /// for every string value that the reader takes (the script address, the proxy server and the
    /// bypass list), for both string types, and whether or not a proxy is switched on: a value
    /// whose last byte is half a character is no string with that byte dropped, so the whole read
    /// is unreadable and the route closes; it never goes direct, and a bypass list never reads as
    /// a note beside a route. The registry crate's setter checks, in a debug build, that a string
    /// ends in a NUL pair, but only for the types it names, so each value is written with its
    /// type by number (`Other(1)` is the plain string type, `Other(2)` the expandable one) and a
    /// value of one byte reaches the registry through the safe call. The case asserts what the one
    /// query returns for each value, then the unreadable reason; the three-byte value is the one
    /// the setter accepts by name too. The pure case of `registry_text` holds the same rule.
    #[test]
    fn a_string_value_of_an_odd_number_of_bytes_closes_the_route() {
        const FORMS: [(u32, &[u8]); 4] =
            [(1, &[0x61]), (1, &[0x00]), (2, &[0x61]), (1, &[0x61, 0, 0])];
        for name in ["AutoConfigURL", "ProxyServer", "ProxyOverride"] {
            for switched_on in [false, true] {
                for (number, bytes) in FORMS {
                    let scratch = Scratch::new();
                    let locations = scratch.locations();
                    let user = scratch.key("user");
                    if switched_on {
                        user.set_u32("ProxyEnable", 1).expect("sets");
                        if name != "ProxyServer" {
                            user.set_string("ProxyServer", "proxy.example.com:8080")
                                .expect("sets");
                        }
                    }
                    user.set_bytes(name, Type::Other(number), bytes)
                        .expect("sets");
                    let mut buffer = [0; VALUE_LIMIT];
                    assert_eq!(
                        query::query(&user, name, &mut buffer),
                        query::Queried::Held(Type::from(number), bytes),
                        "what the query returns for {name} of type {number} and {bytes:?}"
                    );
                    let followed = route(&locations);
                    assert!(
                        matches!(
                            &followed,
                            Followed::Closed(closed)
                                if closed.reason == Reason::Unreadable
                                    && closed.from == Source::WindowsUser
                        ),
                        "{name} of type {number} and {bytes:?}, proxy on {switched_on}: {followed:?}"
                    );
                }
            }
        }
    }

    /// KR-REQ-10.02: where the policy `ProxySettingsPerUser` is 0 the machine's key is read, and
    /// every sentence says the machine's settings; any other number, or none, leaves the user's.
    #[test]
    fn the_policy_that_makes_the_settings_the_machines_moves_the_read_to_the_machines_key() {
        let scratch = Scratch::new();
        let locations = scratch.locations();
        let user = scratch.key("user");
        user.set_u32("ProxyEnable", 1).expect("sets");
        user.set_string("ProxyServer", "user.example.com:8080")
            .expect("sets");
        let machine = scratch.key("machine");
        machine.set_u32("ProxyEnable", 1).expect("sets");
        machine
            .set_string("ProxyServer", "machine.example.com:8080")
            .expect("sets");
        let policy = scratch.key("policy");

        let proxy_of = |source: Source, expected: &str| match route(&locations) {
            Followed::Through(proxy, _, from) => {
                assert_eq!(from, source);
                assert_eq!(proxy.to_string(), expected);
            }
            other => panic!("expected the proxy: {other:?}"),
        };
        // No policy: the user's.
        proxy_of(Source::WindowsUser, "http://user.example.com:8080/");
        // The policy says the settings are per user.
        policy.set_u32("ProxySettingsPerUser", 1).expect("sets");
        proxy_of(Source::WindowsUser, "http://user.example.com:8080/");
        // The policy says they are the machine's.
        policy.set_u32("ProxySettingsPerUser", 0).expect("sets");
        proxy_of(Source::WindowsMachine, "http://machine.example.com:8080/");
        // A policy of the wrong type is not read as leaving the settings the user's, and the
        // refusal names the machine's settings: the policy is the machine's.
        policy
            .set_string("ProxySettingsPerUser", "0")
            .expect("sets");
        assert!(matches!(
            route(&locations),
            Followed::Closed(closed)
                if closed.reason == Reason::Unreadable && closed.from == Source::WindowsMachine
        ));
    }

    /// KR-REQ-10.02: a value is read up to 64 KiB, 65,536 bytes, and a value of one byte more (two
    /// for a string, whose bytes come in pairs) is an unreadable setting: a key that holds one
    /// closes the route although the plain values name a proxy, and is never read as naming
    /// nothing. A blob at the bound is read, and as no layout holds it, it says nothing, so the
    /// proxy that the plain values name is the route; a string at the bound is read, whole.
    #[test]
    fn a_value_up_to_the_bound_is_read_and_a_value_over_it_is_not() {
        let scratch = Scratch::new();
        let locations = scratch.locations();
        let user = scratch.key("user");
        let connections = scratch.key(r"user\Connections");
        user.set_u32("ProxyEnable", 1).expect("sets");
        user.set_string("ProxyServer", "proxy.example.com:8080")
            .expect("sets");
        let unreadable = |followed: &Followed| matches!(followed, Followed::Closed(closed) if closed.reason == Reason::Unreadable);
        let proxy = |followed: &Followed| {
            matches!(followed, Followed::Through(proxy, ..)
                if proxy.to_string() == "http://proxy.example.com:8080/")
        };
        for (length, kept) in [(65_536, true), (65_537, false), (200_000, false)] {
            connections
                .set_bytes("DefaultConnectionSettings", Type::Bytes, &vec![0; length])
                .expect("sets");
            let followed = route(&locations);
            assert!(
                if kept {
                    proxy(&followed)
                } else {
                    unreadable(&followed)
                },
                "a blob of {length} bytes: {followed:?}"
            );
        }
        connections
            .remove_value("DefaultConnectionSettings")
            .expect("removes");
        // A string of 32,767 characters and its NUL is 65,536 bytes; one character more is over.
        for (characters, kept) in [(32_767, true), (32_768, false), (65_536, false)] {
            user.set_string("ProxyOverride", "a".repeat(characters))
                .expect("sets");
            let followed = route(&locations);
            assert!(
                if kept {
                    matches!(&followed, Followed::Through(_, notes, _) if notes.bypass_list)
                } else {
                    unreadable(&followed)
                },
                "a bypass list of {characters} characters: {followed:?}"
            );
        }
        user.remove_value("ProxyOverride").expect("removes");
        for (characters, kept) in [(32_767, true), (32_768, false)] {
            user.set_string("AutoConfigURL", "a".repeat(characters))
                .expect("sets");
            let followed = route(&locations);
            assert!(
                if kept {
                    matches!(&followed, Followed::Closed(closed) if closed.reason == Reason::Pac)
                } else {
                    unreadable(&followed)
                },
                "a script address of {characters} characters: {followed:?}"
            );
        }
    }

    /// KR-REQ-10.02: the one query on a scratch key. A value of each size up to the limit is held
    /// with the type and the bytes it has, a number of eight bytes and a string are held as they
    /// are (the query checks no type), a value of one byte more than the limit is over it and
    /// spoils nothing in the buffer the next query is made into, a name that is not there is
    /// absent, and a name with a NUL in it is not asked for.
    #[test]
    fn the_query_reads_a_value_of_each_size_up_to_the_limit_and_nothing_beyond() {
        let scratch = Scratch::new();
        let key = scratch.key("user");
        let show = |queried: &query::Queried<'_>| match queried {
            query::Queried::Held(kind, bytes) => format!("held {kind:?}, {} bytes", bytes.len()),
            other => format!("{other:?}"),
        };
        let mut buffer = [0xaa; VALUE_LIMIT];
        for length in [0, 1, 65_535, 65_536] {
            let bytes = vec![0x5a; length];
            key.set_bytes("Blob", Type::Bytes, &bytes).expect("sets");
            let queried = query::query(&key, "Blob", &mut buffer);
            assert!(
                matches!(&queried, query::Queried::Held(Type::Bytes, held) if *held == bytes.as_slice()),
                "a blob of {length} bytes: {}",
                show(&queried)
            );
        }
        for length in [65_537, 200_000] {
            key.set_bytes("Blob", Type::Bytes, &vec![0x5a; length])
                .expect("sets");
            let queried = query::query(&key, "Blob", &mut buffer);
            assert_eq!(queried, query::Queried::Over, "a blob of {length} bytes");
        }
        key.set_u32("Number", 1).expect("sets");
        assert_eq!(
            query::query(&key, "Number", &mut buffer),
            query::Queried::Held(Type::U32, &[1, 0, 0, 0]),
            "a number after a value that was over the limit"
        );
        key.set_u64("Wide", 1).expect("sets");
        assert_eq!(
            query::query(&key, "Wide", &mut buffer),
            query::Queried::Held(Type::U64, &[1, 0, 0, 0, 0, 0, 0, 0])
        );
        key.set_string("Text", "ab").expect("sets");
        assert_eq!(
            query::query(&key, "Text", &mut buffer),
            query::Queried::Held(Type::String, &[b'a', 0, b'b', 0, 0, 0])
        );
        assert_eq!(
            query::query(&key, "Missing", &mut buffer),
            query::Queried::Absent
        );
        assert_eq!(
            query::query(&key, "Num\0ber", &mut buffer),
            query::Queried::Failed
        );
    }

    /// KR-REQ-10.02: a number is read as a number of four bytes and of the number type only: a
    /// number of eight bytes, and four bytes of another type, are a value of the wrong type, so the
    /// route closes, for the switch of the manual proxy and for the policy alike.
    #[test]
    fn a_number_of_eight_bytes_or_of_another_type_closes_the_route() {
        let scratch = Scratch::new();
        let locations = scratch.locations();
        let user = scratch.key("user");
        user.set_string("ProxyServer", "proxy.example.com:8080")
            .expect("sets");
        user.set_u32("ProxyEnable", 1).expect("sets");
        assert!(matches!(route(&locations), Followed::Through(..)));
        let unreadable = |followed: &Followed| matches!(followed, Followed::Closed(closed) if closed.reason == Reason::Unreadable);
        user.set_u64("ProxyEnable", 1).expect("sets");
        let followed = route(&locations);
        assert!(
            unreadable(&followed),
            "ProxyEnable of eight bytes: {followed:?}"
        );
        user.set_bytes("ProxyEnable", Type::Bytes, &1_u32.to_le_bytes())
            .expect("sets");
        let followed = route(&locations);
        assert!(unreadable(&followed), "ProxyEnable as bytes: {followed:?}");
        user.set_u32("ProxyEnable", 1).expect("sets");

        let policy = scratch.key("policy");
        policy.set_u32("ProxySettingsPerUser", 0).expect("sets");
        assert!(matches!(route(&locations), Followed::Direct(..)));
        policy.set_u64("ProxySettingsPerUser", 0).expect("sets");
        let followed = route(&locations);
        assert!(
            matches!(&followed, Followed::Closed(closed)
                if closed.reason == Reason::Unreadable && closed.from == Source::WindowsMachine),
            "ProxySettingsPerUser of eight bytes: {followed:?}"
        );
    }

    /// KR-REQ-10.02: a value of no bytes and one of one byte under the bound are read like any
    /// other: a blob of either says nothing, so the proxy the plain values name is the route.
    #[test]
    fn a_blob_of_no_bytes_and_one_of_one_byte_under_the_bound_are_read() {
        let scratch = Scratch::new();
        let locations = scratch.locations();
        let user = scratch.key("user");
        let connections = scratch.key(r"user\Connections");
        user.set_u32("ProxyEnable", 1).expect("sets");
        user.set_string("ProxyServer", "proxy.example.com:8080")
            .expect("sets");
        for length in [0, 65_535] {
            connections
                .set_bytes("DefaultConnectionSettings", Type::Bytes, &vec![0; length])
                .expect("sets");
            let followed = route(&locations);
            assert!(
                matches!(&followed, Followed::Through(..)),
                "a blob of {length} bytes: {followed:?}"
            );
        }
    }

    /// KR-REQ-10.02: the scratch key of a case is gone when its guard is dropped, whatever the case
    /// wrote below it, and a key that a killed run left under the same name is removed when the
    /// name is taken again, so that no case reads what an earlier run left.
    #[test]
    fn a_scratch_key_is_removed_when_its_guard_is_dropped_and_a_left_one_when_its_name_is_taken() {
        let path = {
            let scratch = Scratch::new();
            scratch.key("user").set_u32("ProxyEnable", 1).expect("sets");
            scratch.key(r"user\Connections");
            assert!(CURRENT_USER.open(&scratch.path).is_ok());
            scratch.path.clone()
        };
        assert!(
            CURRENT_USER.open(&path).is_err(),
            "the key {path} is left behind"
        );
        // A key that an earlier run left, with a value and a subkey of its own.
        let left = format!(r"{path}-left");
        CURRENT_USER
            .create(format!(r"{left}\stale"))
            .expect("makes the key a killed run would leave");
        CURRENT_USER
            .create(&left)
            .expect("opens it")
            .set_u32("ProxyEnable", 1)
            .expect("sets");
        let scratch = Scratch::at(left.clone());
        assert!(
            CURRENT_USER.open(format!(r"{left}\stale")).is_err(),
            "the key that an earlier run left was not removed"
        );
        // The value that the set-up wrote on the key itself, read at that key: it is not found.
        let stale = CURRENT_USER.open(&left).expect("the scratch key");
        assert!(
            matches!(found(stale.get_u32("ProxyEnable")), Ok(None)),
            "the value that an earlier run left was not removed"
        );
        drop(stale);
        drop(scratch);
        assert!(CURRENT_USER.open(&left).is_err());
    }

    /// KR-REQ-10.02: the reader's own places on this machine. Each is the hive and the path that
    /// the settings are kept at (the user's Internet settings, the policy that makes them the
    /// machine's, and the machine's settings), written out here and not by the constants that the
    /// reader uses; the user's key and the machine's key open; a path that only the machine's hive
    /// holds is found there and is absent under the user's, so that the hive is the one asked for;
    /// and the reader's whole read of them, by the platform's own reader, gives the Windows form
    /// and not an unreadable store. It reads only, and asserts nothing about what the places hold:
    /// a machine with a proxy set, or none, gives the same. The policy's key stays without a case
    /// of its own: a machine has it only where a policy was set, and its absence is a valid state.
    #[test]
    fn this_machines_own_places_are_read_in_the_windows_form() {
        let locations = Locations::of_this_machine();
        let place = |hive, path: &str| Place {
            hive,
            path: path.to_owned(),
        };
        assert_eq!(
            locations.user,
            place(
                Hive::CurrentUser,
                r"Software\Microsoft\Windows\CurrentVersion\Internet Settings"
            )
        );
        assert_eq!(
            locations.policy,
            place(
                Hive::LocalMachine,
                r"SOFTWARE\Policies\Microsoft\Windows\CurrentVersion\Internet Settings"
            )
        );
        assert_eq!(
            locations.machine,
            place(
                Hive::LocalMachine,
                r"SOFTWARE\Microsoft\Windows\CurrentVersion\Internet Settings"
            )
        );
        assert!(
            matches!(read(&locations), Raw::Windows(_)),
            "the machine's own places were not read as Windows settings"
        );
        assert!(
            matches!(open(&locations.user), Ok(Some(_))),
            "the user's Internet settings key does not open"
        );
        assert!(
            matches!(open(&locations.machine), Ok(Some(_))),
            "the machine's Internet settings key does not open"
        );
        // The hardware description is a key of the machine's hive that every Windows has and the
        // user's hive does not.
        let hardware = r"HARDWARE\DESCRIPTION\System";
        assert!(
            matches!(open(&place(Hive::LocalMachine, hardware)), Ok(Some(_))),
            "a key of the machine's hive is not found there"
        );
        assert!(
            matches!(open(&place(Hive::CurrentUser, hardware)), Ok(None)),
            "a key of the machine's hive is found under the user's"
        );
        assert!(matches!(
            Registry::at(locations).read(),
            Reading::Read(Raw::Windows(_))
        ));
        assert!(
            matches!(super::super::System.read(), Reading::Read(Raw::Windows(_))),
            "the platform's own reader did not read the Windows settings"
        );
    }

    /// KR-REQ-10.02: a key that this account may not read is an error, never an absence. The
    /// machine's `SECURITY` key lets the system account query it and no other, an account with
    /// full rights over the machine included, so the open is refused; the user's source given as
    /// that place is unreadable, and the route closes from the user's source. On a runner that
    /// runs as the system account the key opens and the case fails: it does not skip.
    #[test]
    fn a_key_the_account_may_not_read_is_an_error_and_not_an_absence() {
        let refused = Place {
            hive: Hive::LocalMachine,
            path: "SECURITY".to_owned(),
        };
        assert!(
            matches!(open(&refused), Err(())),
            "the key SECURITY opened or was absent for this account: a runner that runs as the \
             system account fails this case"
        );
        let scratch = Scratch::new();
        let mut locations = scratch.locations();
        locations.user = refused;
        assert!(
            matches!(read(&locations), Raw::Unreadable(Source::WindowsUser)),
            "a key the account may not read was not an unreadable user source"
        );
        let followed = route(&locations);
        assert!(
            matches!(
                &followed,
                Followed::Closed(closed)
                    if closed.reason == Reason::Unreadable && closed.from == Source::WindowsUser
            ),
            "{followed:?}"
        );
    }

    /// KR-REQ-10.02: a handle opened with the right to write and not to query is refused by the
    /// registry when the value is queried: the one query answers refused, and the value read is an
    /// error, not an absence. The same value through a handle opened for reading is held.
    #[test]
    fn a_handle_without_the_right_to_query_is_refused_and_its_value_is_an_error() {
        let scratch = Scratch::new();
        let readable = scratch.key("user");
        readable.set_u32("ProxyEnable", 1).expect("sets");
        let writer = CURRENT_USER
            .options()
            .write()
            .open(format!(r"{}\user", scratch.path))
            .expect("opens the key with the right to write only");
        let mut buffer = [0; VALUE_LIMIT];
        assert_eq!(
            query::query(&writer, "ProxyEnable", &mut buffer),
            query::Queried::Refused
        );
        assert!(
            value(Some(&writer), "ProxyEnable", &mut buffer).is_err(),
            "a value that the handle may not query was not an error"
        );
        assert_eq!(
            query::query(&readable, "ProxyEnable", &mut buffer),
            query::Queried::Held(Type::U32, &[1, 0, 0, 0])
        );
    }
}
