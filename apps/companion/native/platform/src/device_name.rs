//! The name this device offers a host when it pairs.
//!
//! The person who owns the host confirms this name in the pairing ceremony and reads it again in the
//! list of paired devices, so it has to say which device this is. A computer's host name does. A
//! phone's does not: the system gives an application the same host name on every phone
//! (`localhost`), and the person's own name for an iPhone is kept from an application that does not
//! hold the entitlement for it. So a phone's name comes from the platform, through this plugin's
//! native half: the name the person gave the device, where the system lets an application read it,
//! and otherwise the model's name (`iPhone`, `iPad`, or the maker and model on Android).
//!
//! [`offered`] decides from what the native half said, the host name and the system, and reads
//! nothing itself. [`ask`] puts the question to the native half.

use std::net::IpAddr;

use kr_protocol::pairing::{DeviceName, DevicePlatform, MAX_DEVICE_NAME_LEN};
use serde::Deserialize;
use tauri::{AppHandle, Runtime};

/// What a device offers when nothing it can say of itself is a name.
pub const FALLBACK: &str = "A KalaReach companion";

/// What a system says when it has no name to give.
const PLACEHOLDERS: [&str; 2] = ["(none)", "unknown"];

/// What the native half says of a phone, each fact as the system gave it. Whether a fact is a name
/// is decided in [`offered`].
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
pub struct Facts {
    /// The name the person gave the device, where the system lets an application read it. iOS gives
    /// its generic `iPhone` or `iPad` here to an application without the entitlement.
    pub name: Option<String>,
    /// Who made the device, on the systems that say.
    pub maker: Option<String>,
    /// The device's model.
    pub model: Option<String>,
}

/// The name a device of `system` offers a host.
///
/// A phone offers what its native half said: the name the person gave it, else its model's name
/// (with its maker's when it has one, unless the model already carries it). It never offers its
/// host name. A computer offers its host name, without the local network's suffix. A name that is
/// empty, made of dots and spaces only, an address, `localhost` or a placeholder is no name: the
/// next source is tried, and the fixed [`FALLBACK`] stands when none is left. Control characters
/// become spaces, and a name over the bound of its type is cut at a character boundary.
#[must_use]
pub fn offered(system: DevicePlatform, native: &Facts, host_name: Option<&str>) -> DeviceName {
    let named = match system {
        DevicePlatform::Ios | DevicePlatform::Android => native
            .name
            .as_deref()
            .and_then(usable)
            .or_else(|| model_name(native)),
        DevicePlatform::Macos | DevicePlatform::Windows | DevicePlatform::Linux => {
            host_name.and_then(|host| usable(host.trim().trim_end_matches(".local")))
        }
    };
    named
        .and_then(|name| DeviceName::new(name).ok())
        .unwrap_or_else(|| DeviceName::new(FALLBACK).expect("a fixed name"))
}

/// The model's name: the model, with the maker before it unless the model begins with it.
fn model_name(native: &Facts) -> Option<String> {
    let model = native.model.as_deref().and_then(usable)?;
    let Some(maker) = native.maker.as_deref().and_then(usable) else {
        return Some(model);
    };
    if model.to_lowercase().starts_with(&maker.to_lowercase()) {
        return Some(model);
    }
    usable(&format!("{} {model}", capitalised(&maker)))
}

/// `text` with its first letter in capitals: Android says `samsung`, where the maker writes
/// `Samsung`.
fn capitalised(text: &str) -> String {
    let mut characters = text.chars();
    characters.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(characters).collect()
    })
}

/// `text` as a name, when it is one.
fn usable(text: &str) -> Option<String> {
    let spaced: String = text
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    let name = within_bound(spaced.trim());
    (!is_generic(name)).then(|| name.to_owned())
}

/// `text`, cut at a character boundary when it is over the bound of a device name.
fn within_bound(text: &str) -> &str {
    if text.len() <= MAX_DEVICE_NAME_LEN {
        return text;
    }
    let mut end = MAX_DEVICE_NAME_LEN;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].trim_end()
}

/// Whether `name` is what a system says when it has no name of the device: nothing to read in it,
/// `localhost` (or a name in that domain), a placeholder, or an address.
fn is_generic(name: &str) -> bool {
    let first_label = name.split('.').next().unwrap_or_default();
    !name.chars().any(char::is_alphanumeric)
        || first_label.eq_ignore_ascii_case("localhost")
        || PLACEHOLDERS
            .iter()
            .any(|placeholder| name.eq_ignore_ascii_case(placeholder))
        || name.trim_matches(['[', ']']).parse::<IpAddr>().is_ok()
}

/// Asks the native half what the system says of this device. Only a phone has one to ask: a
/// computer says nothing, and its host name is its name.
///
/// The call waits for the answer, so it is made from a thread that may wait. A native half that
/// cannot answer says nothing either, and the name is then the fixed fallback.
#[must_use]
pub fn ask<R: Runtime>(app: &AppHandle<R>) -> Facts {
    #[cfg(mobile)]
    {
        use tauri::Manager as _;

        let platform = app.state::<crate::Platform<R>>();
        platform
            .call_blocking::<Facts>("deviceFacts", ())
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "the platform was not asked for this device's name");
                Facts::default()
            })
    }
    #[cfg(not(mobile))]
    {
        let _ = app;
        Facts::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(name: Option<&str>, maker: Option<&str>, model: Option<&str>) -> Facts {
        let own = |text: Option<&str>| text.map(str::to_owned);
        Facts {
            name: own(name),
            maker: own(maker),
            model: own(model),
        }
    }

    fn phone(system: DevicePlatform, native: &Facts, host_name: &str) -> String {
        offered(system, native, Some(host_name)).as_str().to_owned()
    }

    fn computer(host_name: Option<&str>) -> String {
        offered(DevicePlatform::Macos, &Facts::default(), host_name)
            .as_str()
            .to_owned()
    }

    /// What the native halves send is what this module reads, with a fact the system did not give
    /// left out or null.
    #[test]
    fn the_native_answers_are_read() {
        let read = |text: &str| serde_json::from_str::<Facts>(text).expect("facts");
        assert_eq!(
            read(r#"{"name":"iPhone","model":"iPhone"}"#),
            facts(Some("iPhone"), None, Some("iPhone"))
        );
        assert_eq!(
            read(r#"{"name":null,"maker":"Google","model":"Pixel 8"}"#),
            facts(None, Some("Google"), Some("Pixel 8"))
        );
        assert_eq!(read("{}"), Facts::default());
    }

    /// The name the person gave the device is offered as it is: nothing is added to it, and a
    /// host name that says nothing does not change it.
    #[test]
    fn a_phone_offers_the_name_its_person_gave_it() {
        let named = facts(Some("Ravi’s Pixel"), Some("Google"), Some("Pixel 8"));
        assert_eq!(
            phone(DevicePlatform::Android, &named, "localhost"),
            "Ravi’s Pixel"
        );
        let padded = facts(Some("  Ravi’s iPhone \n"), None, Some("iPhone"));
        assert_eq!(
            phone(DevicePlatform::Ios, &padded, "localhost"),
            "Ravi’s iPhone"
        );
    }

    /// An iPhone's system gives an application the model's own name; that is a name.
    #[test]
    fn an_iphone_without_its_persons_name_offers_the_models_name() {
        let generic = facts(Some("iPhone"), None, Some("iPhone"));
        assert_eq!(phone(DevicePlatform::Ios, &generic, "localhost"), "iPhone");
        let ipad = facts(None, None, Some("iPad"));
        assert_eq!(phone(DevicePlatform::Ios, &ipad, "localhost"), "iPad");
    }

    /// A phone never offers its host name, whatever it says: the name the platform gave, or the
    /// model's, stands in its place.
    #[test]
    fn a_phone_never_offers_its_host_name() {
        let pixel = facts(None, Some("Google"), Some("Pixel 8"));
        for host in [
            "localhost",
            "localhost.localdomain",
            "...",
            " ",
            "",
            "127.0.0.1",
            "::1",
            "android-3f9a8b7c1d2e4f60",
        ] {
            assert_eq!(
                phone(DevicePlatform::Android, &pixel, host),
                "Google Pixel 8",
                "host name {host:?}"
            );
        }
    }

    /// The maker comes before the model's name unless the model carries it, in the capitals the
    /// maker writes it with.
    #[test]
    fn an_android_phone_without_its_persons_name_offers_its_maker_and_model() {
        let named = |maker: &str, model: &str| {
            phone(
                DevicePlatform::Android,
                &facts(None, Some(maker), Some(model)),
                "localhost",
            )
        };
        assert_eq!(named("Google", "Pixel 8"), "Google Pixel 8");
        assert_eq!(named("samsung", "SM-S918B"), "Samsung SM-S918B");
        assert_eq!(named("OnePlus", "OnePlus 12"), "OnePlus 12");
        assert_eq!(named("motorola", "Motorola Edge"), "Motorola Edge");
        assert_eq!(named("unknown", "Pixel 8"), "Pixel 8");
        assert_eq!(named("", "Pixel 8"), "Pixel 8");
        let model_alone = facts(Some("localhost"), None, Some("Pixel 8"));
        assert_eq!(
            phone(DevicePlatform::Android, &model_alone, "localhost"),
            "Pixel 8"
        );
    }

    /// A platform that says nothing usable leaves the fixed fallback, never the host name.
    #[test]
    fn a_phone_the_platform_says_nothing_of_offers_the_fixed_name() {
        let silent = Facts::default();
        for system in [DevicePlatform::Ios, DevicePlatform::Android] {
            assert_eq!(phone(system, &silent, "localhost"), FALLBACK);
            assert_eq!(phone(system, &silent, "Ravi-iPhone"), FALLBACK);
            assert_eq!(
                offered(system, &silent, None).as_str(),
                FALLBACK,
                "no host name"
            );
        }
        let blank = facts(Some(" \t"), Some(""), Some("..."));
        assert_eq!(
            phone(DevicePlatform::Android, &blank, "localhost"),
            FALLBACK
        );
        let maker_alone = facts(None, Some("Google"), None);
        assert_eq!(
            phone(DevicePlatform::Android, &maker_alone, "localhost"),
            FALLBACK
        );
    }

    /// A computer keeps its host name, without the local network's suffix, and its platform's
    /// answer, which it has none of, is not asked.
    #[test]
    fn a_computer_offers_its_host_name() {
        assert_eq!(computer(Some("studio-mbp.local")), "studio-mbp");
        assert_eq!(computer(Some("  studio-mbp \n")), "studio-mbp");
        assert_eq!(computer(Some("DESKTOP-4F2K")), "DESKTOP-4F2K");
        let said = facts(Some("iPhone"), Some("Google"), Some("Pixel 8"));
        for system in [
            DevicePlatform::Macos,
            DevicePlatform::Windows,
            DevicePlatform::Linux,
        ] {
            assert_eq!(phone(system, &said, "workshop"), "workshop");
        }
    }

    /// A computer whose host name is generic offers the fixed name, as one with no host name does.
    #[test]
    fn a_computer_with_a_generic_host_name_offers_the_fixed_name() {
        for host in [
            "localhost",
            "LocalHost",
            "localhost.localdomain",
            "localhost.local",
            "",
            "   ",
            ".local",
            "...",
            " . . ",
            "(none)",
            "unknown",
            "127.0.0.1",
            "192.168.1.20",
            "::1",
            "[::1]",
            "fe80::1",
        ] {
            assert_eq!(computer(Some(host)), FALLBACK, "host name {host:?}");
        }
        assert_eq!(computer(None), FALLBACK);
        // A name that only begins like one of those is a name.
        assert_eq!(computer(Some("localhost-lab")), "localhost-lab");
        assert_eq!(computer(Some("unknown-soldier")), "unknown-soldier");
        assert_eq!(computer(Some("10-gate")), "10-gate");
    }

    /// A name over the bound of its type is cut to it, at a character boundary and without the
    /// space it ended on, on a phone and on a computer; one at the bound is kept whole.
    #[test]
    fn a_name_over_the_bound_is_cut_at_a_character_boundary() {
        let at_the_bound = "n".repeat(MAX_DEVICE_NAME_LEN);
        assert_eq!(computer(Some(&at_the_bound)), at_the_bound);

        let long = "n".repeat(MAX_DEVICE_NAME_LEN + 40);
        assert_eq!(computer(Some(&long)), at_the_bound);
        let named = facts(Some(&long), None, Some("iPhone"));
        assert_eq!(
            phone(DevicePlatform::Ios, &named, "localhost"),
            at_the_bound
        );

        // Three bytes each: the bound falls inside the 43rd character.
        let wide = "日".repeat(50);
        let cut = computer(Some(&wide));
        assert_eq!(cut, "日".repeat(42));
        assert!(cut.len() <= MAX_DEVICE_NAME_LEN);

        let spaced = format!("{} {}", "n".repeat(MAX_DEVICE_NAME_LEN - 1), "tail");
        assert_eq!(computer(Some(&spaced)), "n".repeat(MAX_DEVICE_NAME_LEN - 1));
    }

    /// A control character is no part of a name: it separates words, and at an end it goes.
    #[test]
    fn a_control_character_becomes_a_space() {
        assert_eq!(computer(Some("work\nstation")), "work station");
        assert_eq!(computer(Some("workstation\0")), "workstation");
        let named = facts(Some("Ravi\u{7}’s phone"), None, None);
        assert_eq!(
            phone(DevicePlatform::Android, &named, "localhost"),
            "Ravi ’s phone"
        );
    }
}
