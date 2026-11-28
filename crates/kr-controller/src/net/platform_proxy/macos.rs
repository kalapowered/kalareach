//! The Mac's proxy settings, read from the system configuration store.
//!
//! The store is asked for a fixed list of keys, written as strings: the `kSCPropNet*` constants
//! are extern statics that cannot be read without `unsafe`. Everything is copied into plain data
//! ([`MacOsSettings`]) and interpreted by [`super::route_of`], so what a Mac holds is handled by
//! the same code on every platform. The keychain-held password of a proxy is not in the dictionary
//! and is not read.

use system_configuration::core_foundation::base::CFType;
use system_configuration::core_foundation::dictionary::CFDictionary;
use system_configuration::core_foundation::number::CFNumber;
use system_configuration::core_foundation::string::CFString;
use system_configuration::dynamic_store::SCDynamicStoreBuilder;

use super::{MacOsSettings, Raw, Source};

/// Reads the current proxy dictionary. A dictionary that cannot be had, or a key that holds a
/// value of another type than the store documents, is an unreadable setting: the store cannot say
/// the difference between an error and no settings, and a Mac with no proxy still returns a
/// dictionary.
pub(super) fn read() -> Raw {
    let unreadable = Raw::Unreadable(Source::MacOs);
    let Some(store) = SCDynamicStoreBuilder::new("kalareach").build() else {
        return unreadable;
    };
    let Some(dictionary) = store.get_proxies() else {
        return unreadable;
    };
    settings_of(&dictionary).map_or(unreadable, Raw::MacOs)
}

fn settings_of(dictionary: &CFDictionary<CFString, CFType>) -> Option<MacOsSettings> {
    let value = |key: &str| dictionary.find(CFString::new(key)).map(|item| item.clone());
    // Absent is `Ok(None)`; present with another type is `Err`.
    let number = |key: &str| -> Result<Option<i64>, ()> {
        value(key).map_or(Ok(None), |found| {
            found
                .downcast::<CFNumber>()
                .and_then(|number| number.to_i64())
                .map(Some)
                .ok_or(())
        })
    };
    let text = |key: &str| -> Result<Option<String>, ()> {
        value(key).map_or(Ok(None), |found| {
            found
                .downcast::<CFString>()
                .map(|text| Some(text.to_string()))
                .ok_or(())
        })
    };
    Some(MacOsSettings {
        https_enable: number("HTTPSEnable").ok()?,
        https_host: text("HTTPSProxy").ok()?,
        https_port: number("HTTPSPort").ok()?,
        socks_enable: number("SOCKSEnable").ok()?,
        pac_enable: number("ProxyAutoConfigEnable").ok()?,
        discovery_enable: number("ProxyAutoDiscoveryEnable").ok()?,
        holds_exceptions: value("ExceptionsList").is_some(),
    })
}

#[cfg(test)]
mod tests {
    use super::super::{Followed, Reading, route_of};
    use super::*;
    use kr_protocol::hostinfo::configuration::NetworkSelection;
    use kr_protocol::scalars::Nullable;

    /// What `scutil --proxy` prints for each key of the dictionary, at the top level.
    fn scutil_keys() -> std::collections::BTreeMap<String, String> {
        let output = std::process::Command::new("/usr/sbin/scutil")
            .arg("--proxy")
            .output()
            .expect("scutil runs");
        assert!(output.status.success(), "scutil --proxy answers");
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| line.strip_prefix("  "))
            .filter(|line| !line.starts_with(' '))
            .filter_map(|line| line.split_once(" : "))
            .map(|(key, value)| (key.to_owned(), value.to_owned()))
            .collect()
    }

    /// KR-REQ-10.02: the store returns a dictionary on this Mac, the reader's fixed keys equal the
    /// ones `scutil --proxy` prints for the same dictionary, and with the key on and no proxy set
    /// the route is direct. A Mac that shows any proxy key skips with its reason: the case says
    /// what a Mac with no proxy gives, and does not set one.
    #[test]
    fn the_real_store_gives_the_keys_scutil_prints() {
        let Raw::MacOs(settings) = read() else {
            panic!("the store returned no dictionary on this Mac");
        };
        let keys = scutil_keys();
        let number = |key: &str| keys.get(key).and_then(|value| value.parse::<i64>().ok());
        assert_eq!(settings.https_enable, number("HTTPSEnable"));
        assert_eq!(settings.socks_enable, number("SOCKSEnable"));
        assert_eq!(settings.pac_enable, number("ProxyAutoConfigEnable"));
        assert_eq!(
            settings.discovery_enable,
            number("ProxyAutoDiscoveryEnable")
        );
        assert_eq!(settings.https_port, number("HTTPSPort"));
        assert_eq!(settings.https_host.as_ref(), keys.get("HTTPSProxy"));
        assert_eq!(
            settings.holds_exceptions,
            keys.contains_key("ExceptionsList")
        );

        let shows_a_proxy = [
            settings.https_enable,
            settings.socks_enable,
            settings.pac_enable,
            settings.discovery_enable,
        ]
        .into_iter()
        .any(|flag| flag == Some(1));
        if shows_a_proxy {
            eprintln!("skipped: this Mac names a proxy setting, and this case does not set one");
            return;
        }
        let network = NetworkSelection {
            platform_proxy: Nullable::some(true),
            ..NetworkSelection::default()
        };
        assert!(
            matches!(
                route_of(&network, &Reading::Read(Raw::MacOs(settings))),
                Followed::Direct(..)
            ),
            "a Mac with no proxy set goes directly"
        );
    }
}
