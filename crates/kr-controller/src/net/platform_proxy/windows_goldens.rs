//! The states of the Windows Internet settings that a capture holds, read from their fixtures.
//!
//! Each fixture holds, for one state, the settings values that matter here (`ProxyEnable`,
//! `ProxyServer`, `ProxyOverride`, `AutoConfigURL`, and the `DefaultConnectionSettings` and
//! `SavedLegacySettings` of the `Connections` subkey) with the registry type of each and its bytes
//! as hexadecimal text, as Windows kept them after the state was written through the system's own
//! interface for the settings. The addresses written are unreachable local ones.

use super::{Followed, Reason, Setting, WindowsSettings};

/// `REG_SZ`.
const STRING: u32 = 1;
/// `REG_BINARY`.
const BYTES: u32 = 3;
/// `REG_DWORD`.
const NUMBER: u32 = 4;

/// The route a captured state names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Named {
    /// The proxy, as a route prints its address.
    Through(&'static str),
    Direct,
    Closed(Reason),
}

impl Named {
    /// Whether `followed` is the route this names.
    pub(super) fn is(self, followed: &Followed) -> bool {
        match (followed, self) {
            (Followed::Through(proxy, ..), Self::Through(address)) => proxy.to_string() == address,
            (Followed::Direct(..), Self::Direct) => true,
            (Followed::Closed(closed), Self::Closed(reason)) => closed.reason == reason,
            _ => false,
        }
    }
}

/// One value of a captured state.
pub(super) struct Captured {
    /// `""` for the settings key, `"Connections"` for its subkey.
    pub subkey: String,
    pub name: String,
    /// The registry type and the bytes; `None` where the value did not exist.
    pub held: Option<(u32, Vec<u8>)>,
}

/// One captured state, and what the capture says its route is.
pub(super) struct State {
    pub name: &'static str,
    pub route: Named,
    /// Whether `ProxyOverride` held a list in the state.
    pub bypass_list: bool,
    pub values: Vec<Captured>,
}

impl State {
    pub(super) fn value(&self, subkey: &str, name: &str) -> &Captured {
        self.values
            .iter()
            .find(|value| value.subkey == subkey && value.name == name)
            .unwrap_or_else(|| panic!("the capture of {} holds no {name}", self.name))
    }

    /// The blob of this state: its `DefaultConnectionSettings`.
    pub(super) fn blob(&self) -> Vec<u8> {
        match &self.value("Connections", "DefaultConnectionSettings").held {
            Some((BYTES, bytes)) => bytes.clone(),
            other => panic!("the capture of {} holds no blob: {other:?}", self.name),
        }
    }

    /// The plain data a read of the registry makes of this state.
    pub(super) fn settings(&self) -> WindowsSettings {
        let number = |name: &str| match &self.value("", name).held {
            None => Setting::Absent,
            Some((NUMBER, bytes)) => bytes
                .as_slice()
                .try_into()
                .map_or(Setting::WrongType, |bytes| {
                    Setting::Set(u32::from_le_bytes(bytes))
                }),
            Some(_) => Setting::WrongType,
        };
        let text = |name: &str| match &self.value("", name).held {
            None => Setting::Absent,
            Some((STRING, bytes)) => Setting::Set(utf16_text(bytes)),
            Some(_) => Setting::WrongType,
        };
        WindowsSettings {
            per_machine: false,
            proxy_enable: number("ProxyEnable"),
            proxy_server: text("ProxyServer"),
            proxy_override: text("ProxyOverride"),
            auto_config_url: text("AutoConfigURL"),
            connections_blob: Setting::Set(self.blob()),
        }
    }
}

/// The text of a `REG_SZ` value: UTF-16 with its terminating zero.
fn utf16_text(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    String::from_utf16(units.strip_suffix(&[0]).unwrap_or(&units)).expect("text")
}

fn from_hex(hex: &str) -> Vec<u8> {
    (0..hex.len() / 2)
        .map(|at| u8::from_str_radix(&hex[2 * at..2 * at + 2], 16).expect("hexadecimal text"))
        .collect()
}

fn parse(name: &'static str, route: Named, bypass_list: bool, text: &str) -> State {
    let document: serde_json::Value = serde_json::from_str(text).expect("a capture");
    let values = document["Focus"]
        .as_array()
        .expect("a list of values")
        .iter()
        .map(|value| {
            let held = value["Present"].as_bool().expect("a flag").then(|| {
                let kind = value["Kind"]
                    .as_str()
                    .expect("a type")
                    .parse()
                    .expect("a number");
                (kind, from_hex(value["Hex"].as_str().expect("bytes")))
            });
            Captured {
                subkey: value["Path"].as_str().expect("a path").to_owned(),
                name: value["Name"].as_str().expect("a name").to_owned(),
                held,
            }
        })
        .collect();
    State {
        name,
        route,
        bypass_list,
        values,
    }
}

/// The six captured states, in the order they were written: a manual proxy; the manual proxy
/// switched off after it was on; a script address; the script switched off after it was on; both
/// together; and nothing.
pub(super) fn all() -> Vec<State> {
    macro_rules! fixture {
        ($file:literal) => {
            include_str!(concat!(
                "../../../tests/fixtures/windows-internet-settings/",
                $file
            ))
        };
    }
    vec![
        parse(
            "manual",
            Named::Through("http://127.0.0.1:9/"),
            true,
            fixture!("manual.json"),
        ),
        parse(
            "manual-off-after-on",
            Named::Direct,
            true,
            fixture!("manual-off-after-on.json"),
        ),
        parse(
            "pac",
            Named::Closed(Reason::Pac),
            true,
            fixture!("pac.json"),
        ),
        parse(
            "pac-off-after-on",
            Named::Direct,
            true,
            fixture!("pac-off-after-on.json"),
        ),
        parse(
            "manual-and-pac",
            Named::Closed(Reason::Pac),
            true,
            fixture!("manual-and-pac.json"),
        ),
        parse("none", Named::Direct, false, fixture!("none.json")),
    ]
}
