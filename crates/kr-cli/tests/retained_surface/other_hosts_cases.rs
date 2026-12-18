//! The cases of the places that another host builds: what a condition is for each system, which
//! places a reading leaves out, and the closed check over a crate of files with no build. A place is
//! left out only where its condition is provably false for the reading and not provably false for the
//! other host; an unknown, a place whose own condition no host meets and a condition that cannot be
//! read stay in the check. The limit is a place for one host inside a place for the other host, which
//! each reading leaves to the other.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::compiler::{self, Meta, PLAN, Platform};
use super::condition;
use super::other_hosts::{self, Systems};

const SYSTEMS: [&str; 3] = ["linux", "macos", "windows"];

fn attributes(text: &str) -> Vec<syn::Attribute> {
    syn::parse_str::<syn::ItemFn>(&format!("{text} fn f() {{}}"))
        .expect("an item")
        .attrs
}

/// The systems for which the attributes are provably false.
fn false_for(text: &str) -> Vec<&'static str> {
    let attrs = attributes(text);
    SYSTEMS
        .into_iter()
        .filter(|system| condition::false_on(&attrs, "a.rs", system).expect("a readable condition"))
        .collect()
}

#[test]
fn a_condition_is_false_for_a_system_only_where_it_is_provably_false_there() {
    // The operating system and the family are known.
    assert_eq!(
        false_for(r#"#[cfg(target_os = "linux")]"#),
        ["macos", "windows"]
    );
    assert_eq!(false_for(r#"#[cfg(not(target_os = "linux"))]"#), ["linux"]);
    assert_eq!(false_for("#[cfg(unix)]"), ["windows"]);
    assert_eq!(false_for("#[cfg(windows)]"), ["linux", "macos"]);
    assert_eq!(false_for(r#"#[cfg(target_family = "unix")]"#), ["windows"]);
    assert_eq!(
        false_for(r#"#[cfg(target_family = "windows")]"#),
        ["linux", "macos"]
    );
    assert_eq!(false_for(r#"#[cfg(target_os = "ios")]"#), SYSTEMS);
    // `test` and a feature are unknown: nothing is false for them, and an unknown beside a false
    // name is false only through the false one.
    assert!(false_for("#[cfg(test)]").is_empty());
    assert!(false_for("#[cfg(not(test))]").is_empty());
    assert!(false_for(r#"#[cfg(feature = "testing")]"#).is_empty());
    assert_eq!(
        false_for(r#"#[cfg(all(test, feature = "testing", target_os = "linux"))]"#),
        ["macos", "windows"]
    );
    assert_eq!(false_for("#[cfg(all(test, unix))]"), ["windows"]);
    assert!(false_for(r#"#[cfg(any(test, target_os = "linux"))]"#).is_empty());
    assert_eq!(
        false_for(r#"#[cfg(all(unix, not(target_os = "macos")))]"#),
        ["macos", "windows"]
    );
    // Every `cfg` on a place counts, and an attribute that is no `cfg` is no condition.
    assert_eq!(
        false_for(r#"#[cfg(unix)] #[cfg(target_os = "linux")]"#),
        ["macos", "windows"]
    );
    assert!(false_for("#[allow(dead_code)]").is_empty());
    assert_eq!(false_for("#[cfg(false)]"), SYSTEMS);
    assert!(false_for("#[cfg(true)]").is_empty());
}

#[test]
fn a_condition_that_cannot_be_read_is_an_error_and_never_false() {
    for text in [
        "#[cfg(target_os = 1)]",
        r#"#[cfg(target_os = "linux" == 1)]"#,
        "#[cfg(not())]",
        // Whatever else is written on the place: a `cfg` that is false for the system, before or after.
        r#"#[cfg(target_os = "linux")] #[cfg(not())]"#,
        r#"#[cfg(not())] #[cfg(target_os = "linux")]"#,
    ] {
        for system in SYSTEMS {
            assert!(
                condition::false_on(&attributes(text), "a.rs", system).is_err(),
                "{text} on {system}"
            );
        }
    }
}

#[test]
fn a_reading_leaves_a_place_out_only_where_the_other_host_may_build_it() {
    let macos = Systems::of(["macos"]).expect("a host");
    let linux = Systems::of(["linux"]).expect("a host");
    let both = Systems::of(["linux", "macos"]).expect("the hosts");
    let linux_only = r#"#[cfg(all(test, feature = "testing", target_os = "linux"))]"#;
    let macos_only = r#"#[cfg(target_os = "macos")]"#;
    let leaves = |systems: &Systems, text: &str| systems.leaves(&attributes(text), "a.rs");

    // False here, and possible on the other host: left to it.
    assert!(leaves(&macos, linux_only));
    assert!(leaves(&linux, macos_only));
    // Possible here: read here.
    assert!(!leaves(&macos, macos_only));
    assert!(!leaves(&linux, linux_only));
    // Unknown here: never left out.
    assert!(!leaves(&macos, r#"#[cfg(feature = "testing")]"#));
    assert!(!leaves(&macos, "#[cfg(test)]"));
    assert!(!leaves(&macos, r#"#[cfg(any(test, target_os = "linux"))]"#));
    // No condition: read here.
    assert!(!leaves(&macos, "#[allow(dead_code)]"));
    // A place that no host builds stays in the check.
    assert!(!leaves(&macos, r#"#[cfg(target_os = "ios")]"#));
    assert!(!leaves(&linux, r#"#[cfg(target_os = "ios")]"#));
    assert!(!leaves(&macos, "#[cfg(false)]"));
    // Windows is built by every platform.
    assert!(!leaves(&macos, "#[cfg(windows)]"));
    assert!(!leaves(&linux, "#[cfg(windows)]"));
    // A condition that cannot be read leaves nothing out, whatever else is written on the place: the
    // other `cfg` is false for the reading and not for the other host, and is read with the rest.
    assert!(!leaves(&macos, "#[cfg(target_os = 1)]"));
    assert!(!leaves(
        &macos,
        r#"#[cfg(target_os = "linux")] #[cfg(not())]"#
    ));
    assert!(!leaves(
        &linux,
        r#"#[cfg(target_os = "macos")] #[cfg(not())]"#
    ));
    // Two `cfg` that are both readable count together: one false for the reading is enough.
    assert!(leaves(
        &macos,
        r#"#[cfg(unix)] #[cfg(target_os = "linux")]"#
    ));
    assert!(!leaves(
        &macos,
        r#"#[cfg(unix)] #[cfg(target_os = "macos")]"#
    ));
    // A reading of both hosts leaves nothing out.
    assert!(!leaves(&both, linux_only));
    assert!(!leaves(&both, macos_only));
}

#[test]
fn a_reading_by_a_platform_that_is_no_host_leaves_nothing_out() {
    assert_eq!(Systems::of(["other"]), None);
    assert_eq!(Systems::of(["linux", "other"]), None);
    assert_eq!(Systems::of(std::iter::empty::<&str>()), None);
    assert_eq!(
        Systems::of(["macos", "macos"]),
        Systems::of(["macos"]),
        "a platform that is named twice is read once"
    );
}

#[test]
fn the_places_of_a_file_that_another_host_builds_are_found_by_their_attributes() {
    let macos = Systems::of(["macos"]).expect("a host");
    let text = "pub struct S {\n    #[cfg(target_os = \"linux\")]\n    pub a: u8,\n    pub b: u8,\n}\npub enum E {\n    #[cfg(target_os = \"linux\")]\n    A,\n    B,\n}\npub trait T {\n    #[cfg(target_os = \"linux\")]\n    fn f(&self);\n}\nimpl S {\n    #[cfg(target_os = \"linux\")]\n    pub fn g(&self) {}\n    pub fn h(&self) {}\n}\n#[cfg(target_os = \"linux\")]\nfn i() {}\nfn j() {\n    #[cfg(target_os = \"linux\")]\n    fn k() {}\n}\n";
    let starts: Vec<usize> = other_hosts::spans(text, "a.rs", &macos)
        .into_iter()
        .map(|(start, _)| start.0)
        .collect();
    assert_eq!(starts, [2, 7, 12, 16, 20, 23]);
    let none = Systems::of(["linux"]).expect("a host");
    assert!(other_hosts::spans(text, "a.rs", &none).is_empty());
    // A file whose own condition is another host's is one place, from its start to its end.
    let whole = other_hosts::spans(
        "#![cfg(target_os = \"linux\")]\nfn a() {}\n",
        "a.rs",
        &macos,
    );
    assert_eq!(whole, [((1, 1), (usize::MAX, usize::MAX))]);
    // A file that does not parse has no place: the closed check reads its tokens whole.
    assert!(other_hosts::spans("fn (", "a.rs", &macos).is_empty());
}

fn write(root: &Path, path: &str, text: &str) {
    let file = root.join(path);
    std::fs::create_dir_all(file.parent().expect("a folder")).expect("the folder");
    std::fs::write(file, text).expect("the file");
}

/// A function that holds a token the closed check reads: a wire name.
fn sights(name: &str) -> String {
    format!("pub fn {name}() -> &'static str {{\n    \"agent.turn.cancel\"\n}}\n")
}

const LIB: &str = r#"pub fn plain() -> &'static str {
    "agent.turn.cancel"
}

#[cfg(all(test, feature = "testing", target_os = "linux"))]
mod linux_tests {
    pub fn in_a_linux_mod() -> &'static str {
        "agent.turn.cancel"
    }
}

#[cfg(all(test, feature = "testing", target_os = "linux"))]
mod linux_file;

#[cfg(feature = "testing")]
mod unknown_file;

#[cfg(target_os = "macos")]
pub fn macos_only() -> &'static str {
    "agent.turn.cancel"
}

#[cfg(target_os = "ios")]
pub fn ios_only() -> &'static str {
    "agent.turn.cancel"
}

#[cfg(feature = "testing")]
pub fn unknown_here() -> &'static str {
    "agent.turn.cancel"
}

#[cfg(target_os = 1)]
pub fn unreadable() -> &'static str {
    "agent.turn.cancel"
}

pub struct Holder;

impl Holder {
    #[cfg(target_os = "linux")]
    pub fn in_a_linux_method(&self) -> &'static str {
        "agent.turn.cancel"
    }
}
"#;

/// A crate of files with no build: a client crate whose files hold a wire name in each kind of place.
fn crate_of(lib: &str) -> (tempfile::TempDir, Meta, PathBuf) {
    let root = tempfile::tempdir().expect("a folder");
    let src = "crates/kr-gates/src";
    write(root.path(), &format!("{src}/lib.rs"), lib);
    write(
        root.path(),
        &format!("{src}/linux_file.rs"),
        &format!("{}\nmod deeper;\n", sights("in_a_linux_file")),
    );
    write(
        root.path(),
        &format!("{src}/linux_file/deeper.rs"),
        &sights("in_a_deeper_file"),
    );
    write(
        root.path(),
        &format!("{src}/unknown_file.rs"),
        &sights("in_an_unknown_file"),
    );
    // No module declares it.
    write(
        root.path(),
        &format!("{src}/orphan.rs"),
        &sights("in_an_orphan"),
    );
    let real = std::fs::canonicalize(root.path()).expect("the root");
    let folder = real.join("crates/kr-gates");
    let mut meta = Meta::default();
    meta.members.insert(folder.clone(), "kr_gates".to_owned());
    meta.folders.insert("kr_gates".to_owned(), folder.clone());
    meta.roots
        .insert("kr_gates".to_owned(), vec![folder.join("src/lib.rs")]);
    (root, meta, real)
}

fn platform(name: &str) -> Platform {
    Platform {
        name: name.to_owned(),
        builds: PLAN
            .iter()
            .map(|config| (config.name.to_owned(), 0, true))
            .collect(),
        canary: Ok(7),
        ..Platform::default()
    }
}

/// The items the closed check calls `Unread` when no report covers anything, for a reading by the
/// platforms named.
fn unread(root: &Path, meta: &Meta, platforms: &[&str]) -> BTreeSet<String> {
    let platforms: Vec<Platform> = platforms.iter().copied().map(platform).collect();
    compiler::merge(root, meta, &platforms, &[], &[])
        .expect("the reading is complete")
        .into_iter()
        .map(|sighting| sighting.name)
        .collect()
}

fn names(list: &[&str]) -> BTreeSet<String> {
    list.iter().map(|name| (*name).to_owned()).collect()
}

/// What every reading calls `Unread`: a token with no condition, an unknown one, a place that no host
/// builds, a file that no module declares, and a place whose condition cannot be read.
const EVERYWHERE: [&str; 6] = [
    "plain",
    "ios_only",
    "unknown_here",
    "in_an_unknown_file",
    "in_an_orphan",
    "unreadable",
];

#[test]
fn a_reading_by_macos_leaves_out_what_only_linux_builds() {
    let (root, meta, _) = crate_of(LIB);
    let mut expected = names(&EVERYWHERE);
    expected.insert("macos_only".to_owned());
    assert_eq!(unread(root.path(), &meta, &["macos"]), expected);
}

#[test]
fn a_reading_by_linux_leaves_out_what_only_macos_builds() {
    let (root, meta, _) = crate_of(LIB);
    let mut expected = names(&EVERYWHERE);
    expected.extend(names(&[
        "in_a_linux_mod",
        "in_a_linux_file",
        "in_a_deeper_file",
        "Holder::in_a_linux_method",
    ]));
    assert_eq!(unread(root.path(), &meta, &["linux"]), expected);
}

#[test]
fn a_reading_by_both_hosts_leaves_nothing_out() {
    let (root, meta, _) = crate_of(LIB);
    let mut expected = names(&EVERYWHERE);
    expected.extend(names(&[
        "macos_only",
        "in_a_linux_mod",
        "in_a_linux_file",
        "in_a_deeper_file",
        "Holder::in_a_linux_method",
    ]));
    assert_eq!(unread(root.path(), &meta, &["linux", "macos"]), expected);
}

#[test]
fn an_unknown_condition_stays_unread_in_every_reading() {
    let (root, meta, _) = crate_of(LIB);
    for platforms in [&["macos"][..], &["linux"], &["linux", "macos"]] {
        let found = unread(root.path(), &meta, platforms);
        for name in ["unknown_here", "in_an_unknown_file"] {
            assert!(found.contains(name), "{platforms:?}: {name} is left out");
        }
    }
}

#[test]
fn a_place_whose_own_condition_no_host_meets_stays_unread_in_every_reading() {
    let (root, meta, _) = crate_of(LIB);
    for platforms in [&["macos"][..], &["linux"], &["linux", "macos"]] {
        let found = unread(root.path(), &meta, platforms);
        assert!(found.contains("ios_only"), "{platforms:?}: left out");
    }
}

/// The limit of the reading: a place is read by its own condition and not with the places around it.
/// `on_neither` is built by no host, yet each host's reading leaves it to the other: macOS because
/// Linux may build the function, Linux because macOS may build the module. Nothing is lost by this, as
/// no build of either host holds a mutation in it, and a reading of both hosts reads it.
#[test]
fn a_place_for_one_host_inside_a_place_for_the_other_is_read_by_no_one_host() {
    let lib = "#[cfg(target_os = \"macos\")]\nmod on_macos {\n    #[cfg(target_os = \"linux\")]\n    pub fn on_neither() -> &'static str {\n        \"agent.turn.cancel\"\n    }\n}\n";
    let (root, meta, _) = crate_of(lib);
    for platforms in [&["macos"][..], &["linux"]] {
        let found = unread(root.path(), &meta, platforms);
        assert!(!found.contains("on_neither"), "{platforms:?}: {found:?}");
    }
    let found = unread(root.path(), &meta, &["linux", "macos"]);
    assert!(found.contains("on_neither"), "{found:?}");
}

#[test]
fn a_condition_that_cannot_be_read_leaves_nothing_out() {
    let (root, meta, _) = crate_of(LIB);
    for platforms in [&["macos"][..], &["linux"], &["linux", "macos"]] {
        let found = unread(root.path(), &meta, platforms);
        assert!(found.contains("unreadable"), "{platforms:?}: left out");
    }
}

#[test]
fn the_files_that_only_another_host_reads_are_the_ones_its_places_declare() {
    let (_root, meta, real) = crate_of(LIB);
    let roots = &meta.roots["kr_gates"];
    let src = real.join("crates/kr-gates/src");
    let macos = Systems::of(["macos"]).expect("a host");
    assert_eq!(
        other_hosts::files("kr_gates", roots, &real, &macos).expect("the walk"),
        BTreeSet::from([src.join("linux_file.rs"), src.join("linux_file/deeper.rs")])
    );
    let both = Systems::of(["linux", "macos"]).expect("the hosts");
    assert!(
        other_hosts::files("kr_gates", roots, &real, &both)
            .expect("the walk")
            .is_empty()
    );
}

#[test]
fn a_walk_of_the_modules_that_fails_leaves_no_file_out_and_the_places_still_go() {
    // A module that no file holds: legal where its condition is false, and the walk that reads every
    // place cannot place it.
    let lib = format!("{LIB}\n#[cfg(feature = \"absent\")]\nmod missing;\n");
    let (root, meta, real) = crate_of(&lib);
    let macos = Systems::of(["macos"]).expect("a host");
    assert!(
        other_hosts::files("kr_gates", &meta.roots["kr_gates"], &real, &macos)
            .expect_err("a walk that fails")
            .contains("mod missing is at no file")
    );
    let found = unread(root.path(), &meta, &["macos"]);
    for name in ["in_a_linux_file", "in_a_deeper_file"] {
        assert!(found.contains(name), "{name} is left out");
    }
    assert!(!found.contains("in_a_linux_mod"), "{found:?}");
    assert!(!found.contains("Holder::in_a_linux_method"), "{found:?}");
}

#[test]
fn a_crate_with_no_known_root_leaves_no_file_out() {
    let (root, mut meta, _) = crate_of(LIB);
    meta.roots.clear();
    let found = unread(root.path(), &meta, &["macos"]);
    for name in ["in_a_linux_file", "in_a_deeper_file"] {
        assert!(found.contains(name), "{name} is left out");
    }
    assert!(!found.contains("in_a_linux_mod"), "{found:?}");
}
