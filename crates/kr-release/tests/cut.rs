//! The kind of a release cut, tester or production, is read from what the checkout carries, and the
//! bundled catalogue a release reads follows that kind.
//!
//! The checkouts here are made in a temporary folder with the few files the cases read. The cases
//! that run `check` and `sign` over a Windows tree build it with the repository's own
//! `scripts/build-release.sh`.

use std::path::Path;
use std::process::{Command, Output};
use std::time::Duration;

use kr_release::cut::Cut;
use kr_release::guard;
use serde_json::json;

#[path = "support/bounded.rs"]
mod bounded_run;
use bounded_run::bounded;

/// How long one call of the release tool may take.
const TOOL_BOUND: Duration = Duration::from_secs(120);

/// How long the release script may take.
#[cfg(unix)]
const SCRIPT_BOUND: Duration = Duration::from_secs(300);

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
    let refused = kind(stray.path(), MACOS).expect_err("two channel folders");
    assert!(refused.contains("2 channel folders"), "{refused}");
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

/// The tester bundle's root file, whose root-role key identifiers a tester build compiles in.
const TESTER_ROOT: &str = "bundled-plugins-tester/metadata/root.json";

/// A key identifier's shape, made up here: 64 hexadecimal digits that belong to no key.
fn made_up(digit: char) -> String {
    digit.to_string().repeat(64)
}

/// A root document whose root role names the identifiers.
fn root_naming(identifiers: &[String]) -> String {
    json!({ "signed": { "roles": { "root": { "keyids": identifiers } } } }).to_string()
}

fn put(root: &Path, path: &str, contents: &[u8]) {
    let file = root.join(path);
    std::fs::create_dir_all(file.parent().expect("a parent")).expect("a directory");
    std::fs::write(file, contents).expect("a file");
}

/// A checkout whose tester bundle's root file is the text given.
fn checkout_with_root_text(text: &str) -> tempfile::TempDir {
    let checkout = tempfile::tempdir().expect("a directory");
    put(checkout.path(), TESTER_ROOT, text.as_bytes());
    checkout
}

/// A checkout whose tester bundle's root file names the identifiers.
fn checkout_with_tester_root(identifiers: &[String]) -> tempfile::TempDir {
    checkout_with_root_text(&root_naming(identifiers))
}

/// The bytes of a stand-in program.
fn plain() -> Vec<u8> {
    b"\x7fELF a stand-in program".to_vec()
}

/// The bytes of a stand-in program that holds the identifiers, among other bytes.
fn holding(identifiers: &[&str]) -> Vec<u8> {
    let mut bytes = plain();
    for identifier in identifiers {
        bytes.extend_from_slice(b" [");
        bytes.extend_from_slice(identifier.as_bytes());
        bytes.extend_from_slice(b"] ");
    }
    bytes
}

/// A tree of stand-in files and a manifest that holds no identifier: a file of the list that is
/// named `release.json` is the manifest instead.
fn tree_of(files: &[(&str, Vec<u8>)]) -> tempfile::TempDir {
    let tree = tempfile::tempdir().expect("a directory");
    put(tree.path(), "release.json", b"{}");
    for (path, contents) in files {
        put(tree.path(), path, contents);
    }
    tree
}

/// A production tree holds none of the tester catalogue root's key identifiers: one in a program is
/// refused, so is one in a file of `share/`, and so is one in the manifest, each with the file and
/// the count and no value. The same tree with none passes, which is the control.
#[test]
fn a_production_tree_that_holds_a_tester_identifier_is_refused() {
    let identifiers = [made_up('a'), made_up('b')];
    let both = [identifiers[0].as_str(), identifiers[1].as_str()];
    let checkout = checkout_with_tester_root(&identifiers);
    let held = |tree: &Path| guard::held(tree, checkout.path(), Cut::Production, LINUX);

    let clean = tree_of(&[
        ("bin/kr", plain()),
        ("bin/kr-worker", plain()),
        ("share/notice.txt", plain()),
    ]);
    assert_eq!(
        held(clean.path()).expect("the control: a tree that holds no identifier"),
        None,
        "a production tree has no controller count"
    );

    for (planted_in, planted, count) in [
        ("bin/kr-worker", &both[..1], 1),
        ("share/notice.txt", &both[..], 2),
        ("release.json", &both[..1], 1),
    ] {
        // The file that holds the identifiers stands last in the list, so it replaces the plain one.
        let tree = tree_of(&[
            ("bin/kr", plain()),
            ("bin/kr-worker", plain()),
            ("share/notice.txt", plain()),
            (planted_in, holding(planted)),
        ]);
        let refused = held(tree.path()).expect_err("a refusal").to_string();
        assert!(refused.contains(planted_in), "{refused}");
        assert!(refused.contains(&format!("holds {count}")), "{refused}");
        for identifier in &identifiers {
            assert!(!refused.contains(identifier.as_str()), "a value is shown");
        }
    }
}

/// An identifier that stands inside a longer run of hexadecimal digits is still an identifier in a
/// production tree: the match is of the identifier's bytes wherever they stand, and the tree is
/// refused with the file and the count. One digit fewer is not the identifier, which is the control.
#[test]
fn an_identifier_inside_a_longer_run_of_digits_is_refused_in_a_production_tree() {
    let identifier = made_up('a');
    let checkout = checkout_with_tester_root(std::slice::from_ref(&identifier));
    let held = |tree: &Path| guard::held(tree, checkout.path(), Cut::Production, LINUX);

    let short = tree_of(&[
        ("bin/kr", plain()),
        (
            "share/notice.txt",
            format!("07{}", &identifier[1..]).into_bytes(),
        ),
    ]);
    assert_eq!(
        held(short.path()).expect("the control: one digit fewer is no identifier"),
        None,
        "a production tree has no controller count"
    );

    let longer = tree_of(&[
        ("bin/kr", plain()),
        ("share/notice.txt", format!("07{identifier}9f").into_bytes()),
    ]);
    let refused = held(longer.path()).expect_err("a refusal").to_string();
    assert!(refused.contains("share/notice.txt holds 1"), "{refused}");
    assert!(!refused.contains(identifier.as_str()), "a value is shown");
}

/// Neither cut may add a tester identifier to the manifest through a signer's key.
#[test]
fn the_text_that_sign_saves_is_held_for_both_cuts() {
    let identifier = made_up('a');
    let checkout = checkout_with_tester_root(std::slice::from_ref(&identifier));
    let plain = json!({ "signatures": [] }).to_string().into_bytes();
    let signed = json!({ "signatures": [{ "keyid": identifier.as_str() }] })
        .to_string()
        .into_bytes();

    for cut in [Cut::Tester, Cut::Production] {
        assert!(
            guard::saved(checkout.path(), cut, &plain).is_ok(),
            "the control: text that holds no identifier passes for the {cut:?} cut"
        );
        let refused = guard::saved(checkout.path(), cut, &signed)
            .expect_err("sign accepted a tester identifier in the saved manifest")
            .to_string();
        assert!(refused.contains("release.json holds 1"), "{refused}");
        assert!(refused.contains(cut.name()), "{refused}");
        assert!(!refused.contains(identifier.as_str()), "a value is shown");
    }
}

/// A tester controller needs every identifier. Even when it has them all, no other file may
/// contain one. A production tree must exclude the identifiers from its controller too.
#[test]
fn a_tester_tree_needs_every_identifier_in_its_controller() {
    let identifiers = [made_up('a'), made_up('b')];
    let both = [identifiers[0].as_str(), identifiers[1].as_str()];
    let checkout = checkout_with_tester_root(&identifiers);
    let held = |tree: &Path, cut: Cut| guard::held(tree, checkout.path(), cut, LINUX);

    let controller = "bin/kr-controller";
    let built = tree_of(&[(controller, holding(&both))]);
    let mut others: Vec<_> = kr_protocol::update::required_programs(LINUX)
        .map(|program| format!("bin/{program}"))
        .filter(|path| path != controller)
        .collect();
    others.extend([
        "shells/bash/package/bin/bash".to_owned(),
        "shells/fish/package/bin/fish".to_owned(),
        "shells/zsh/package/bin/zsh".to_owned(),
        "share/notice.txt".to_owned(),
        format!("share/{controller}"),
        "release.json".to_owned(),
    ]);
    for path in &others {
        put(built.path(), path, b"{}");
    }
    assert_eq!(
        held(built.path(), Cut::Tester)
            .expect("the control: a controller built with the tester catalogue root"),
        Some(2),
        "the count of identifiers the controller holds"
    );
    let refused = held(built.path(), Cut::Production)
        .expect_err("a refusal")
        .to_string();
    assert!(refused.contains("bin/kr-controller"), "{refused}");

    // Change one file at a time, leaving the complete controller in place.
    for path in &others {
        put(built.path(), path, &holding(&[both[1], both[1]]));
        let Err(refused) = held(built.path(), Cut::Tester) else {
            panic!("a tester identifier passed in {path}");
        };
        let refused = refused.to_string();
        assert!(refused.contains("tester tree"), "{refused}");
        assert!(
            refused.contains(&format!("1 of its files hold some: {path} holds 1")),
            "{refused}"
        );
        assert!(!refused.contains(both[1]), "a value is shown");
        put(built.path(), path, b"{}");
    }
    put(built.path(), "bin/kr-worker", &holding(&both));
    put(built.path(), "release.json", &holding(&both[..1]));
    let refused = held(built.path(), Cut::Tester)
        .expect_err("a tester tree with two affected files")
        .to_string();
    assert!(refused.contains("2 of its files hold some"), "{refused}");
    assert!(refused.contains("bin/kr-worker holds 2"), "{refused}");
    assert!(refused.contains("release.json holds 1"), "{refused}");
    for identifier in both {
        assert!(!refused.contains(identifier), "a value is shown");
    }

    let moved = tree_of(&[
        ("bin/kr", holding(&both)),
        ("bin/kr-controller", plain()),
        ("share/notice.txt", plain()),
    ]);
    let refused = held(moved.path(), Cut::Tester)
        .expect_err("a refusal")
        .to_string();
    assert!(
        refused.contains("bin/kr-controller holds 0 of the tester catalogue root's 2"),
        "{refused}"
    );

    let short = tree_of(&[
        ("bin/kr", plain()),
        ("bin/kr-controller", holding(&both[..1])),
    ]);
    let refused = held(short.path(), Cut::Tester)
        .expect_err("a refusal")
        .to_string();
    assert!(
        refused.contains("holds 1 of the tester catalogue root's 2"),
        "{refused}"
    );

    let none = tree_of(&[("bin/kr", plain())]);
    let refused = held(none.path(), Cut::Tester)
        .expect_err("a refusal")
        .to_string();
    assert!(
        refused.contains("carries no bin/kr-controller"),
        "{refused}"
    );
}

/// The check cannot be made without the tester bundle's root file, and it reads at least one
/// identifier of 64 lower-case hexadecimal digits from it: a checkout without the file, a root that
/// names none, and one that names a value of another shape, a short one or one in upper case each
/// stop the check of either kind, and the stop is not a tree that holds nothing. The control is a
/// root that names lower-case identifiers, which the other cases use.
#[test]
fn a_tester_root_that_cannot_be_read_as_identifiers_stops_the_check_of_either_kind() {
    let tree = tree_of(&[("bin/kr", plain()), ("bin/kr-controller", plain())]);
    let no_file = tempfile::tempdir().expect("a directory");
    let none = checkout_with_tester_root(&[]);
    let short = checkout_with_tester_root(&["abc".to_owned()]);
    let upper = checkout_with_tester_root(&[made_up('A')]);
    let mixed = checkout_with_tester_root(&[made_up('a'), format!("{}B", "a".repeat(63))]);
    let not_text = checkout_with_root_text(
        &json!({ "signed": { "roles": { "root": { "keyids": [7] } } } }).to_string(),
    );
    for (checkout, said) in [
        (no_file.path(), "cannot be read"),
        (none.path(), "names no root-role key identifiers"),
        (short.path(), "not 64 lower-case hexadecimal digits"),
        (upper.path(), "not 64 lower-case hexadecimal digits"),
        (
            mixed.path(),
            "1 root-role key identifiers that are not 64 lower-case",
        ),
        (not_text.path(), "is not text"),
    ] {
        for cut in [Cut::Production, Cut::Tester] {
            let refused = guard::held(tree.path(), checkout, cut, LINUX)
                .expect_err("a refusal")
                .to_string();
            assert!(refused.contains(said), "{cut:?}: {refused}");
        }
    }
    let lower = checkout_with_tester_root(&[made_up('a')]);
    guard::held(tree.path(), lower.path(), Cut::Production, LINUX)
        .expect("the control: an identifier in lower case is read");
}

/// A tree sealed under a root that the checkout commits for a channel other than the cut's own is
/// refused, and one sealed under the root of its own channel, or under a root that the checkout does
/// not commit (a run's own), is not. The two channel folders stand together in the first checkout,
/// which a non-Windows cut refuses, so the cut is given. On a checkout that carries the tester
/// channel only, a Windows tree is a production tree, and the tester channel's root is refused for
/// it.
#[test]
fn a_tree_sealed_under_a_root_the_checkout_commits_for_another_channel_is_refused() {
    let tester_root = made_up('c');
    let production_root = made_up('d');
    let own_root = made_up('e');
    let checkout = tempfile::tempdir().expect("a directory");
    put(
        checkout.path(),
        "release/tester-channel/root.json",
        root_naming(std::slice::from_ref(&tester_root)).as_bytes(),
    );
    put(
        checkout.path(),
        "release/production-channel/root.json",
        root_naming(std::slice::from_ref(&production_root)).as_bytes(),
    );
    let sealed_under = |root: &String| {
        tree_of(&[(
            "share/update-root.json",
            root_naming(std::slice::from_ref(root)).into_bytes(),
        )])
    };

    for (cut, own, other, other_channel) in [
        (
            Cut::Tester,
            &tester_root,
            &production_root,
            "production-channel",
        ),
        (
            Cut::Production,
            &production_root,
            &tester_root,
            "tester-channel",
        ),
    ] {
        let tree = sealed_under(own);
        let under_own = guard::channel(tree.path(), checkout.path(), cut);
        assert!(
            under_own.is_ok(),
            "{cut:?} under its own root: {under_own:?}"
        );
        let tree = sealed_under(&own_root);
        let under_none = guard::channel(tree.path(), checkout.path(), cut);
        assert!(
            under_none.is_ok(),
            "{cut:?} under a root no channel commits: {under_none:?}"
        );
        let tree = sealed_under(other);
        let refused = guard::channel(tree.path(), checkout.path(), cut)
            .expect_err("a refusal")
            .to_string();
        assert!(refused.contains(other_channel), "{cut:?}: {refused}");
        assert!(refused.contains(cut.name()), "{cut:?}: {refused}");
        assert!(!refused.contains(other.as_str()), "a value is shown");
    }

    // The checkout of today carries the tester channel only, and a Windows tree is a production tree.
    let tester_only = checkout_with(&["tester-channel"]);
    put(
        tester_only.path(),
        "release/tester-channel/root.json",
        root_naming(std::slice::from_ref(&tester_root)).as_bytes(),
    );
    let windows = Cut::of(tester_only.path(), WINDOWS).expect("a production cut");
    let tree = sealed_under(&tester_root);
    let refused = guard::channel(tree.path(), tester_only.path(), windows)
        .expect_err("a refusal")
        .to_string();
    assert!(refused.contains("tester-channel"), "{refused}");
}

/// One call of `kr-release` under the bound.
fn tool(arguments: &[&str]) -> Output {
    let step = format!("kr-release {}", arguments.first().copied().unwrap_or(""));
    bounded(
        Command::new(env!("CARGO_BIN_EXE_kr-release")).args(arguments),
        TOOL_BOUND,
        &step,
    )
}

fn path_text(path: &Path) -> &str {
    path.to_str().expect("utf-8")
}

/// The commands print what the checkout makes: `cut` its kind and `plugins-commit` the commit of the
/// lock of that kind, which has to be there; `channel` refuses a tree sealed under a root that the
/// checkout commits for a channel other than the cut's own.
#[test]
fn the_commands_print_what_the_checkout_makes_and_refuse_what_it_does_not() {
    const COMMIT: &str = "4254aa6e62e585478ff8dcff5518f23c7263f4ce";
    let lock = json!({ "source": { "commit": COMMIT } }).to_string();
    let said = |output: &Output| String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let why = |output: &Output| String::from_utf8_lossy(&output.stderr).into_owned();

    let tester = checkout_with(&["tester-channel"]);
    put(
        tester.path(),
        "bundled-plugins-tester.lock",
        lock.as_bytes(),
    );
    let root = path_text(tester.path());
    let kind = tool(&["cut", "--checkout", root, "--target", LINUX]);
    assert!(kind.status.success(), "{}", why(&kind));
    assert_eq!(said(&kind), "tester");
    let commit = tool(&["plugins-commit", "--checkout", root, "--target", LINUX]);
    assert!(commit.status.success(), "{}", why(&commit));
    assert_eq!(said(&commit), COMMIT);
    // A Windows target is a production cut, which reads the production lock: there is none here.
    let windows = tool(&["cut", "--checkout", root, "--target", WINDOWS]);
    assert_eq!(said(&windows), "production");
    let missing = tool(&["plugins-commit", "--checkout", root, "--target", WINDOWS]);
    assert!(!missing.status.success());
    assert!(
        why(&missing).contains("bundled-plugins.lock"),
        "{}",
        why(&missing)
    );

    // The production channel with only the tester lock: the lock of its own kind is not there.
    let production = checkout_with(&["production-channel"]);
    put(
        production.path(),
        "bundled-plugins-tester.lock",
        lock.as_bytes(),
    );
    let root = path_text(production.path());
    let kind = tool(&["cut", "--checkout", root, "--target", LINUX]);
    assert_eq!(said(&kind), "production");
    let missing = tool(&["plugins-commit", "--checkout", root, "--target", LINUX]);
    assert!(!missing.status.success());
    assert!(
        why(&missing).contains("bundled-plugins.lock"),
        "{}",
        why(&missing)
    );

    // No channel folder, and no kind.
    let bare = checkout_with(&[]);
    let unknown = tool(&[
        "cut",
        "--checkout",
        path_text(bare.path()),
        "--target",
        LINUX,
    ]);
    assert!(!unknown.status.success());
    assert!(
        why(&unknown).contains("no channel folder"),
        "{}",
        why(&unknown)
    );

    // The seal's last step: the tree's update root against the checkout's committed channel roots.
    let committed = made_up('c');
    let sealed = |root: &str| {
        tree_of(&[(
            "share/update-root.json",
            root_naming(&[root.to_owned()]).into_bytes(),
        )])
    };
    put(
        tester.path(),
        "release/tester-channel/root.json",
        root_naming(std::slice::from_ref(&committed)).as_bytes(),
    );
    let root = path_text(tester.path());
    for (target, under, passes) in [
        (LINUX, committed.as_str(), true),
        (LINUX, made_up('e').as_str(), true),
        (WINDOWS, committed.as_str(), false),
        (WINDOWS, made_up('e').as_str(), true),
    ] {
        let tree = sealed(under);
        let output = tool(&[
            "channel",
            "--tree",
            path_text(tree.path()),
            "--checkout",
            root,
            "--target",
            target,
        ]);
        assert_eq!(
            output.status.success(),
            passes,
            "{target}: {}",
            why(&output)
        );
        if !passes {
            let refused = why(&output);
            assert!(
                refused.contains(
                    "the update root of this tree is the root committed in release/tester-channel"
                ),
                "{target}: {refused}"
            );
            assert!(
                refused.contains("this is a production cut"),
                "{target}: {refused}"
            );
            assert!(!refused.contains(committed.as_str()), "a value is shown");
        }
    }
}

/// A tree for Windows, which is a production tree, made by the script a release is built with from
/// stand-in programs of this checkout, and the directory that holds it and the keys of its run.
#[cfg(unix)]
fn windows_tree() -> (tempfile::TempDir, std::path::PathBuf) {
    const COMMIT: &str = "4254aa6e62e585478ff8dcff5518f23c7263f4ce";
    let directory = tempfile::Builder::new()
        .prefix("kr-release-cut-")
        .tempdir()
        .expect("a directory");
    let programs = directory.path().join("programs");
    std::fs::create_dir_all(&programs).expect("programs");
    for program in kr_protocol::update::required_programs(WINDOWS) {
        std::fs::write(programs.join(format!("{program}.exe")), "MZ").expect("a program");
    }
    let keys = directory.path().join("keys");
    let made = tool(&["dev-keys", "--out", path_text(&keys)]);
    assert!(
        made.status.success(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );
    let tree = directory.path().join("release");
    let built = bounded(
        Command::new("bash")
            .arg(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../..")
                    .join("scripts/build-release.sh"),
            )
            .args(["--target", WINDOWS, "--release", "0.1.0+4254aa6e62e5"])
            .args([
                "--sequence",
                "3",
                "--commit",
                COMMIT,
                "--floor",
                "windows=10.0",
            ])
            .arg("--programs")
            .arg(&programs)
            .arg("--root")
            .arg(keys.join("root.json"))
            .arg("--out")
            .arg(&tree)
            .arg("--kr-release")
            .arg(env!("CARGO_BIN_EXE_kr-release")),
        SCRIPT_BOUND,
        "the release script",
    );
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    (directory, tree)
}

/// What a refused command wrote to its error stream.
#[cfg(unix)]
fn why(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// A run of `check` or `sign` over `tree` against `checkout`, with the keys of the tree's own run.
#[cfg(unix)]
fn check_or_sign(command: &str, tree: &Path, checkout: &Path, keys: &Path) -> Output {
    let mut arguments = vec![
        command,
        "--tree",
        path_text(tree),
        "--checkout",
        path_text(checkout),
    ];
    let first = keys.join("targets-1.pk8");
    let second = keys.join("targets-2.pk8");
    if command == "sign" {
        arguments.extend(["--key", path_text(&first), "--key", path_text(&second)]);
    }
    tool(&arguments)
}

/// `check` and `sign` run over `tree` against `checkout`, each with its name. The cases that use it
/// assert on the two outputs themselves.
#[cfg(unix)]
fn both_commands(tree: &Path, checkout: &Path, keys: &Path) -> [(&'static str, Output); 2] {
    ["check", "sign"].map(|command| (command, check_or_sign(command, tree, checkout, keys)))
}

/// `check` and `sign` read the manifest of a production tree for the tester catalogue root's
/// identifiers too: a member of `release.json` that no check of the manifest looks at, and that
/// holds an identifier and nothing else of the tree does, is refused by both, with the file and the
/// count and no value. The case runs on Unix only, since it builds the tree with a shell script.
#[cfg(unix)]
#[test]
fn check_and_sign_refuse_a_production_tree_whose_manifest_holds_a_tester_identifier() {
    let (directory, tree) = windows_tree();
    let keys = directory.path().join("keys");
    let identifiers = [made_up('a'), made_up('b')];
    let checkout = checkout_with_tester_root(&identifiers);
    // The control: the stand-in checkout holds the tester bundle's root file and nothing else, so
    // each command goes past the check of the tester catalogue root and stops on the file it reads
    // next, the records' lock.
    for (command, output) in both_commands(&tree, checkout.path(), &keys) {
        assert!(!output.status.success(), "{command}");
        let refused = why(&output);
        assert!(
            refused.contains("docs/releases/records.json"),
            "{command}: {refused}"
        );
        assert!(
            !refused.contains("tester catalogue root"),
            "{command}: {refused}"
        );
    }

    let manifest = tree.join("release.json");
    let mut document: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&manifest).expect("the manifest")).expect("JSON");
    document["note"] = json!(identifiers[0]);
    std::fs::write(&manifest, document.to_string()).expect("a manifest with a member of its own");
    for command in ["check", "sign"] {
        let output = check_or_sign(command, &tree, checkout.path(), &keys);
        assert!(!output.status.success(), "{command}");
        let refused = why(&output);
        assert!(
            refused.contains("1 of its files hold some: release.json holds 1"),
            "{command}: {refused}"
        );
        assert!(
            !refused.contains(identifiers[0].as_str()),
            "a value is shown"
        );
    }
}

/// The form that a workflow brings: a production tree with one file whose name is an identifier and
/// whose contents are plain, and a manifest that the tool's own `manifest` command wrote after the
/// file stood in the tree. The manifest lists the file by its path, so the manifest is the one file
/// that holds the identifier, and `check` and `sign` refuse the tree naming `release.json` and the
/// count, and no value. The case before this one holds a member of the manifest that the command
/// does not write. The case runs on Unix only, since it builds the tree with a shell script.
#[cfg(unix)]
#[test]
fn check_and_sign_refuse_a_production_tree_with_a_file_named_by_an_identifier() {
    const COMMIT: &str = "4254aa6e62e585478ff8dcff5518f23c7263f4ce";
    let (directory, tree) = windows_tree();
    let keys = directory.path().join("keys");
    let identifiers = [made_up('a'), made_up('b')];
    let checkout = checkout_with_tester_root(&identifiers);

    std::fs::write(
        tree.join("share").join(&identifiers[0]),
        "a file with plain contents\n",
    )
    .expect("a file named by an identifier");
    let repository = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let written = tool(&[
        "manifest",
        "--tree",
        path_text(&tree),
        "--checkout",
        path_text(&repository),
        "--release",
        "0.1.0+4254aa6e62e5",
        "--sequence",
        "3",
        "--commit",
        COMMIT,
        "--target",
        WINDOWS,
        "--floor",
        "windows=10.0",
    ]);
    assert!(written.status.success(), "{}", why(&written));
    for command in ["check", "sign"] {
        let output = check_or_sign(command, &tree, checkout.path(), &keys);
        assert!(!output.status.success(), "{command}");
        let refused = why(&output);
        assert!(
            refused.contains("1 of its files hold some: release.json holds 1"),
            "{command}: {refused}"
        );
        assert!(
            !refused.contains(identifiers[0].as_str()),
            "a value is shown"
        );
    }
}

/// `check` and `sign` hold a production tree to the tester catalogue root's identifiers, before the
/// checks of the record and of the manifest: a tree with an identifier in one program is refused by
/// both, with the file and the count and no value. The control is the same tree before the
/// identifier is put in. The case runs on Unix only, since it builds the tree with a shell script.
#[cfg(unix)]
#[test]
fn check_and_sign_refuse_a_production_tree_that_holds_a_tester_identifier() {
    let (directory, tree) = windows_tree();
    let keys = directory.path().join("keys");
    let identifiers = [made_up('a'), made_up('b')];
    let checkout = checkout_with_tester_root(&identifiers);
    // The control: the stand-in checkout holds the tester bundle's root file and nothing else, so
    // each command goes past the check of the tester catalogue root and stops on the file it reads
    // next, the records' lock.
    for (command, output) in both_commands(&tree, checkout.path(), &keys) {
        assert!(!output.status.success(), "{command}");
        let refused = why(&output);
        assert!(
            refused.contains("docs/releases/records.json"),
            "{command}: {refused}"
        );
        assert!(
            !refused.contains("tester catalogue root"),
            "{command}: {refused}"
        );
    }

    let program = kr_protocol::update::required_programs(WINDOWS)
        .next()
        .expect("a program");
    let path = tree.join(format!("bin/{program}.exe"));
    let mut bytes = std::fs::read(&path).expect("the program");
    bytes.extend_from_slice(identifiers[0].as_bytes());
    std::fs::write(&path, bytes).expect("the program holds an identifier");
    for command in ["check", "sign"] {
        let output = check_or_sign(command, &tree, checkout.path(), &keys);
        assert!(!output.status.success(), "{command}");
        let refused = why(&output);
        assert!(
            refused.contains(&format!("bin/{program}.exe holds 1")),
            "{command}: {refused}"
        );
        assert!(refused.contains("tester catalogue root"), "{refused}");
        assert!(
            !refused.contains(identifiers[0].as_str()),
            "a value is shown"
        );
    }
}

/// The seal script's last call of the release tool is `channel`. Run with a release tool that
/// refuses that command and accepts the others, the script stops with that tool's own status, after
/// `manifest`, `check`, `sign` and `verify` and in that order, and it packs nothing. No other case
/// runs the script with a tool that can refuse a step. The case runs on Unix only, since the stand-in
/// tool is a shell script.
#[cfg(unix)]
#[test]
fn the_seal_script_stops_at_a_channel_step_that_refuses() {
    const TARGET: &str = "x86_64-unknown-linux-gnu";
    let scratch = tempfile::tempdir().expect("a directory");
    let tree = scratch.path().join(format!("kalareach-{TARGET}-0.0.0"));
    let manifest = json!({ "signed": {
        "release": "0.0.0",
        "sequence": 1,
        "commit": "4254aa6e62e585478ff8dcff5518f23c7263f4ce",
        "target": TARGET,
        "os_floor": { "system": "glibc", "version": "2.31" },
    } });
    put(&tree, "release.json", manifest.to_string().as_bytes());
    put(&tree, "share/update-root.json", b"{}");
    let calls = scratch.path().join("calls");
    let signer = scratch.path().join("kr-release");
    kr_ipc::testing::place_script(
        &signer,
        format!(
            "#!/bin/sh\necho \"$1\" >> '{}'\n[ \"$1\" != channel ] || exit 7\n",
            calls.display()
        ),
    );
    let root = scratch.path().join("root.json");
    std::fs::write(&root, "{}").expect("a root");
    let key = scratch.path().join("targets-1.pk8");
    std::fs::write(&key, "not read by the script").expect("a key argument");
    let out = scratch.path().join("out");

    let sealed = bounded(
        Command::new("bash")
            .arg(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../..")
                    .join("scripts/seal-release-tree.sh"),
            )
            .arg("--tree")
            .arg(&tree)
            .arg("--checkout")
            .arg(scratch.path())
            .arg("--plugins")
            .arg(scratch.path())
            .arg("--kr-release")
            .arg(&signer)
            .arg("--root")
            .arg(&root)
            .arg("--key")
            .arg(&key)
            .arg("--out")
            .arg(&out),
        SCRIPT_BOUND,
        "the seal script",
    );
    assert_eq!(sealed.status.code(), Some(7), "{}", why(&sealed));
    let calls = std::fs::read_to_string(&calls).expect("the calls of the tool");
    assert_eq!(
        calls.lines().collect::<Vec<_>>(),
        ["manifest", "check", "sign", "verify", "channel"]
    );
    assert!(!out.exists(), "something was packed");
}
