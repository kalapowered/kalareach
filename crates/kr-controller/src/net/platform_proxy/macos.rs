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

/// Reads the current proxy dictionary within [`super::READ_BOUND`], on a thread of its own, and
/// with no second read while one has not returned (see [`super::platform_read_within`]): a store that does
/// not answer is an unreadable setting.
pub(super) fn read() -> Raw {
    static GATE: super::ReadGate = super::ReadGate::new();
    super::platform_read_within(
        &GATE,
        super::READ_BOUND,
        Raw::Unreadable(Source::MacOs),
        read_store,
    )
}

/// Reads the current proxy dictionary. A dictionary that cannot be had, or a key that holds a
/// value of another type than the store documents, is an unreadable setting: the store cannot say
/// the difference between an error and no settings, and a Mac with no proxy still returns a
/// dictionary.
fn read_store() -> Raw {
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
    use super::super::{Followed, ReadGate, Reading, platform_read_within, route_of};
    use super::*;
    use kr_protocol::hostinfo::configuration::NetworkSelection;
    use kr_protocol::scalars::Nullable;

    /// What `scutil --proxy` prints for each key of the dictionary, at the top level. The command
    /// is given [`SCUTIL_BOUND`] to end and its output is read to at most [`SCUTIL_OUTPUT`]
    /// bytes; one that is still running at the bound is ended and collected before the case
    /// fails.
    fn scutil_keys() -> std::collections::BTreeMap<String, String> {
        use std::io::Read;
        use std::process::Stdio;
        use std::time::{Duration, Instant};

        const SCUTIL_BOUND: Duration = Duration::from_secs(30);
        const SCUTIL_OUTPUT: u64 = 1 << 20;
        let mut child = std::process::Command::new("/usr/sbin/scutil")
            .arg("--proxy")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("scutil runs");
        let stdout = child.stdout.take().expect("scutil's output is piped");
        let reader = std::thread::spawn(move || {
            let mut text = Vec::new();
            stdout
                .take(SCUTIL_OUTPUT)
                .read_to_end(&mut text)
                .map(|_| text)
        });
        let deadline = Instant::now() + SCUTIL_BOUND;
        let status = loop {
            if let Some(status) = child.try_wait().expect("scutil is waited for") {
                break status;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                panic!("scutil --proxy did not end within {SCUTIL_BOUND:?}");
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let printed = reader
            .join()
            .expect("the reader of scutil's output ends")
            .expect("scutil's output is read");
        assert!(status.success(), "scutil --proxy answers");
        String::from_utf8_lossy(&printed)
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
    /// what a Mac with no proxy gives, and does not set one. The store is read within 30 seconds,
    /// not within the reader's own bound, which has its own case: a Mac under heavy load answers
    /// late, and the late answer is what this case compares; a store that never answers fails the
    /// case at the bound and does not hang it.
    #[test]
    fn the_real_store_gives_the_keys_scutil_prints() {
        static GATE: ReadGate = ReadGate::new();
        let Raw::MacOs(settings) = platform_read_within(
            &GATE,
            std::time::Duration::from_secs(30),
            Raw::Unreadable(Source::MacOs),
            read_store,
        ) else {
            panic!("the store returned no dictionary on this Mac within 30 seconds");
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
        // The host may hold user information: neither value is printed when they differ.
        assert!(
            settings.https_host.as_ref() == keys.get("HTTPSProxy"),
            "the reader's HTTPSProxy equals the one scutil prints (neither is shown: it may hold user information)"
        );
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
