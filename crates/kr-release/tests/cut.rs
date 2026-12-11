//! The kind of a release cut, tester or production, is read from what the checkout carries, and the
//! bundled catalogue a release reads follows that kind.
//!
//! The checkouts here are made in a temporary folder with the few files the cases read.

use std::path::Path;

use kr_release::cut::Cut;

const MACOS: &str = "aarch64-apple-darwin";
const LINUX: &str = "x86_64-unknown-linux-gnu";
const WINDOWS: &str = "x86_64-pc-windows-msvc";
const WINDOWS_ARM: &str = "aarch64-pc-windows-msvc";

/// A checkout whose `release/` folder holds a `root.json` in each folder named.
fn checkout_with(channels: &[&str]) -> tempfile::TempDir {
    let directory = tempfile::tempdir().expect("a directory");
    for name in channels {
        let folder = directory.path().join("release").join(name);
        std::fs::create_dir_all(&folder).expect("a channel folder");
        std::fs::write(folder.join("root.json"), "{}").expect("a root");
    }
    directory
}

fn kind(checkout: &Path, target: &str) -> Result<Cut, String> {
    Cut::of(checkout, target).map_err(|refusal| refusal.to_string())
}

/// The kind is the channel folder the checkout carries: the tester channel's gives a tester cut and
/// the production channel's a production cut, on every target that is not a Windows one. A checkout
/// that holds both, none, a folder that is neither, or a folder with no root is refused, and the
/// refusal says which.
#[test]
fn the_kind_of_a_cut_is_the_channel_folder_the_checkout_carries() {
    for target in [MACOS, LINUX] {
        let tester = checkout_with(&["tester-channel"]);
        assert_eq!(kind(tester.path(), target), Ok(Cut::Tester), "{target}");
        let production = checkout_with(&["production-channel"]);
        assert_eq!(
            kind(production.path(), target),
            Ok(Cut::Production),
            "{target}"
        );
    }

    let both = checkout_with(&["tester-channel", "production-channel"]);
    let refused = kind(both.path(), MACOS).expect_err("both channel folders");
    assert!(refused.contains("2 channel folders"), "{refused}");

    let none = checkout_with(&[]);
    let refused = kind(none.path(), MACOS).expect_err("no channel folder");
    assert!(refused.contains("no channel folder"), "{refused}");

    // A folder with no root is no channel folder.
    let bare = checkout_with(&[]);
    std::fs::create_dir_all(bare.path().join("release/tester-channel")).expect("a folder");
    let refused = kind(bare.path(), MACOS).expect_err("a folder with no root");
    assert!(refused.contains("no channel folder"), "{refused}");

    let other = checkout_with(&["staging-channel"]);
    let refused = kind(other.path(), MACOS).expect_err("another channel");
    assert!(refused.contains("staging-channel"), "{refused}");

    // A tester folder beside a stray one is two channel folders, not a tester cut.
    let stray = checkout_with(&["tester-channel", "staging-channel"]);
    assert!(kind(stray.path(), MACOS).is_err());
}

/// A Windows target is a production release whatever the checkout's folders say: the tester
/// channel's folder, the production channel's, both, or none.
#[test]
fn a_windows_target_is_a_production_cut_whatever_the_checkout_carries() {
    let folders: [&[&str]; 4] = [
        &["tester-channel"],
        &["production-channel"],
        &["tester-channel", "production-channel"],
        &[],
    ];
    for channels in folders {
        let checkout = checkout_with(channels);
        for target in [WINDOWS, WINDOWS_ARM] {
            assert_eq!(
                kind(checkout.path(), target),
                Ok(Cut::Production),
                "{target} with {channels:?}"
            );
        }
    }
}

/// The two kinds name different bundles, and the names are the ones the records and the tool print.
#[test]
fn each_kind_selects_a_bundle_of_its_own() {
    let tester = Cut::Tester.bundle();
    let production = Cut::Production.bundle();
    assert_eq!(production.lock, "bundled-plugins.lock");
    assert_eq!(tester.lock, "bundled-plugins-tester.lock");
    for (path, folder) in [
        (tester.index, "bundled-plugins-tester/"),
        (tester.targets, "bundled-plugins-tester/"),
        (tester.root, "bundled-plugins-tester/"),
        (production.index, "bundled-plugins/"),
        (production.targets, "bundled-plugins/"),
        (production.root, "bundled-plugins/"),
    ] {
        assert!(path.starts_with(folder), "{path}");
    }
    assert_eq!(Cut::Tester.name(), "tester");
    assert_eq!(Cut::Production.name(), "production");
    assert_eq!(Cut::Tester.channel(), "tester-channel");
    assert_eq!(Cut::Production.channel(), "production-channel");
}
