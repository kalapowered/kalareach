//! What the companion's phone builds link of the description service.
//!
//! Section 22 has mobile not run a model merely to label a host session. A phone shows the titles
//! and descriptions of the host it is paired with, so the app needs no description service, no
//! model crate and no model runtime, and this file reads the app's manifests to show that it has
//! none.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use toml_edit::{DocumentMut, Item};

/// The crates of this workspace that no phone build of the companion links: the description
/// service, the crate that holds the model runtime, and the daemon's own crate, which holds the
/// description host.
const NOT_LINKED: [&str; 3] = ["kr-describe", "kr-describe-model", "kr-controller"];

/// The families of packages that load and run a model, the same families the worker's trusted-core
/// test keeps out of the processes that serve a session. A package belongs to a family when it is
/// the family's name or continues it after a `-` or a `_`, as `llama-cpp-2` and `llama-cpp-sys-2`
/// continue `llama-cpp`.
const MODEL_RUNTIMES: [&str; 7] = [
    "llama-cpp",
    "candle",
    "ort",
    "tract",
    "whisper",
    "onnxruntime",
    "tokenizers",
];

fn of_family(name: &str, family: &str) -> bool {
    name == family
        || name
            .strip_prefix(family)
            .is_some_and(|rest| rest.starts_with('-') || rest.starts_with('_'))
}

/// Whether no phone build may link the package: one of the crates above, or a model runtime.
fn is_not_linked(name: &str) -> bool {
    NOT_LINKED.contains(&name) || MODEL_RUNTIMES.iter().any(|family| of_family(name, family))
}

/// A build target, with the values a manifest's `cfg(...)` can ask of it.
struct Target {
    triple: &'static str,
    os: &'static str,
    vendor: &'static str,
    arch: &'static str,
}

/// Every target the companion is built for on a phone.
const PHONES: [Target; 7] = [
    Target {
        triple: "aarch64-apple-ios",
        os: "ios",
        vendor: "apple",
        arch: "aarch64",
    },
    Target {
        triple: "aarch64-apple-ios-sim",
        os: "ios",
        vendor: "apple",
        arch: "aarch64",
    },
    Target {
        triple: "x86_64-apple-ios",
        os: "ios",
        vendor: "apple",
        arch: "x86_64",
    },
    Target {
        triple: "aarch64-linux-android",
        os: "android",
        vendor: "unknown",
        arch: "aarch64",
    },
    Target {
        triple: "armv7-linux-androideabi",
        os: "android",
        vendor: "unknown",
        arch: "arm",
    },
    Target {
        triple: "i686-linux-android",
        os: "android",
        vendor: "unknown",
        arch: "x86",
    },
    Target {
        triple: "x86_64-linux-android",
        os: "android",
        vendor: "unknown",
        arch: "x86_64",
    },
];

/// A desktop target, which the walk is held against: it links what a phone does not.
const DESKTOP: Target = Target {
    triple: "aarch64-apple-darwin",
    os: "macos",
    vendor: "apple",
    arch: "aarch64",
};

/// A word of a `cfg(...)` expression.
#[derive(Debug, PartialEq)]
enum Word {
    Name(String),
    Text(String),
    Open,
    Close,
    Comma,
    Equals,
}

fn words(expression: &str) -> Vec<Word> {
    let mut found = Vec::new();
    let mut rest = expression.trim();
    while let Some(next) = rest.chars().next() {
        let width = match next {
            '(' => {
                found.push(Word::Open);
                1
            }
            ')' => {
                found.push(Word::Close);
                1
            }
            ',' => {
                found.push(Word::Comma);
                1
            }
            '=' => {
                found.push(Word::Equals);
                1
            }
            '"' => {
                let end = rest[1..].find('"').expect("a closed string in a cfg");
                found.push(Word::Text(rest[1..=end].to_owned()));
                end + 2
            }
            c if c.is_whitespace() => c.len_utf8(),
            _ => {
                let end = rest
                    .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                    .unwrap_or(rest.len());
                assert!(end > 0, "a word of a cfg that this walk reads: {rest:?}");
                found.push(Word::Name(rest[..end].to_owned()));
                end
            }
        };
        rest = &rest[width..];
    }
    found
}

/// Evaluates the expression that starts at `at` for `target`. A form that this walk does not read
/// stops it: skipping a table it cannot read would hide a dependency.
fn evaluate(words: &[Word], at: &mut usize, target: &Target) -> bool {
    let Word::Name(name) = &words[*at] else {
        panic!("a name starts a cfg expression: {:?}", words[*at]);
    };
    *at += 1;
    match words.get(*at) {
        Some(Word::Open) => {
            *at += 1;
            let mut values = Vec::new();
            while words[*at] != Word::Close {
                values.push(evaluate(words, at, target));
                if words[*at] == Word::Comma {
                    *at += 1;
                }
            }
            *at += 1;
            match name.as_str() {
                "all" => values.iter().all(|value| *value),
                "any" => values.iter().any(|value| *value),
                "not" => {
                    assert_eq!(values.len(), 1, "not() takes one expression");
                    !values[0]
                }
                other => panic!("cfg {other}(..) is not a form this walk reads"),
            }
        }
        Some(Word::Equals) => {
            *at += 1;
            let Word::Text(text) = &words[*at] else {
                panic!("a string follows `=` in a cfg: {:?}", words[*at]);
            };
            *at += 1;
            match name.as_str() {
                "target_os" => target.os == text,
                "target_vendor" => target.vendor == text,
                "target_arch" => target.arch == text,
                "target_family" => text == "unix",
                other => panic!("cfg {other} = .. is not a form this walk reads"),
            }
        }
        _ => match name.as_str() {
            "unix" => true,
            "windows" => false,
            other => panic!("cfg {other} is not a form this walk reads"),
        },
    }
}

/// Whether a `[target.<key>.dependencies]` table is in force for `target`.
fn in_force(key: &str, target: &Target) -> bool {
    match key
        .strip_prefix("cfg(")
        .and_then(|rest| rest.strip_suffix(')'))
    {
        Some(expression) => {
            let words = words(expression);
            let mut at = 0;
            let value = evaluate(&words, &mut at, target);
            assert_eq!(at, words.len(), "all of {expression:?} is read");
            value
        }
        None => key == target.triple,
    }
}

/// The workspace: the root manifest, which holds the dependencies the members inherit.
struct Workspace {
    root: PathBuf,
    manifest: DocumentMut,
}

impl Workspace {
    fn open() -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let manifest = read(&root.join("Cargo.toml"));
        Self { root, manifest }
    }
}

fn read(path: &Path) -> DocumentMut {
    std::fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("{} is readable: {error}", path.display()))
        .parse()
        .unwrap_or_else(|error| panic!("{} is a manifest: {error}", path.display()))
}

/// The entries of the `[dependencies]` table of a manifest and of each of its target tables that
/// is in force for `target`. Development and build dependencies are not here: the first are linked
/// by tests only, and the second run on the machine that builds the app.
fn normal_dependencies(document: &DocumentMut, target: &Target) -> Vec<(String, Item)> {
    fn take(found: &mut Vec<(String, Item)>, table: Option<&Item>) {
        if let Some(table) = table.and_then(Item::as_table_like) {
            for (key, entry) in table.iter() {
                found.push((key.to_owned(), entry.clone()));
            }
        }
    }
    let mut found = Vec::new();
    take(&mut found, document.get("dependencies"));
    if let Some(targets) = document.get("target").and_then(Item::as_table_like) {
        for (key, table) in targets.iter() {
            if in_force(key, target) {
                take(&mut found, table.get("dependencies"));
            }
        }
    }
    found
}

/// The package a dependency names, and the manifest of it when the workspace holds it.
fn resolve(
    workspace: &Workspace,
    manifest_dir: &Path,
    key: &str,
    entry: &Item,
) -> (String, Option<PathBuf>) {
    let (spec, base) = if entry.get("workspace").and_then(Item::as_bool) == Some(true) {
        let inherited = workspace
            .manifest
            .get("workspace")
            .and_then(|table| table.get("dependencies"))
            .and_then(|table| table.get(key))
            .unwrap_or_else(|| panic!("the workspace declares {key}"));
        (inherited, workspace.root.as_path())
    } else {
        (entry, manifest_dir)
    };
    let name = spec
        .get("package")
        .or_else(|| entry.get("package"))
        .and_then(Item::as_str)
        .unwrap_or(key)
        .to_owned();
    let path = spec
        .get("path")
        .and_then(Item::as_str)
        .map(|path| base.join(path).join("Cargo.toml"));
    (name, path)
}

/// The packages the normal dependencies of `manifest` reach for `target`, through the crates of
/// this workspace, and the packages it names itself. An optional dependency counts.
fn reached(
    workspace: &Workspace,
    manifest: &Path,
    target: &Target,
) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut direct = BTreeSet::new();
    let mut all = BTreeSet::new();
    let mut visited = BTreeSet::new();
    let mut pending = vec![manifest.to_path_buf()];
    while let Some(next) = pending.pop() {
        if !visited.insert(next.clone()) {
            continue;
        }
        let directory = next.parent().expect("a manifest has a folder");
        for (key, entry) in normal_dependencies(&read(&next), target) {
            let (name, path) = resolve(workspace, directory, &key, &entry);
            if next == manifest {
                direct.insert(name.clone());
            }
            all.insert(name);
            pending.extend(path);
        }
    }
    (direct, all)
}

/// KR-REQ-22.04: the companion's normal dependencies for the iOS and Android targets hold no
/// description service, no description model crate and no model runtime, so a phone runs no model
/// to label a session. What a phone shows of a description is what its host sends.
///
/// The case reads manifests. For each phone target it takes the `[dependencies]` of the companion
/// and the target tables in force, and follows every crate of this workspace they name. An optional
/// dependency counts as linked whether or not a build turns its feature on, so a dependency that
/// only a feature adds is counted and not missed; the companion's phone builds turn on no feature
/// of their own but `custom-protocol`, which names a feature of `tauri`. A model runtime is a
/// package of one of the families in `MODEL_RUNTIMES`, whatever name a dependency gives it.
///
/// It does not read: a build script that links a model runtime by another route; the manifests of
/// crates outside the workspace, so a runtime that such a crate pulls in by its own features is not
/// seen; the lock file; or the linked program itself.
#[test]
fn the_companions_phone_builds_link_no_description_service_and_no_model_runtime() {
    let workspace = Workspace::open();
    let companion = workspace.root.join("apps/companion/src-tauri/Cargo.toml");

    // The reader's own decisions, shown on a manifest written here, so that a decision the
    // companion's manifest does not exercise today is still held: a table named for one target
    // triple, an optional dependency, a dependency known by the package it names, and `all(..)`.
    // The tables are read for an Android phone with an `aarch64` processor and for one with an
    // `arm` processor.
    let probe: DocumentMut = r#"
[dependencies]
optional_one = { version = "1", optional = true }
renamed_one = { package = "llama-cpp-2", version = "1" }

[target.aarch64-linux-android.dependencies]
exact_triple = "1"

[target.x86_64-linux-android.dependencies]
other_triple = "1"

[target.'cfg(all(target_os = "android", target_arch = "aarch64"))'.dependencies]
all_hold = "1"
"#
    .parse()
    .expect("the probe is a manifest");
    let known_to = |triple: &str| -> BTreeSet<String> {
        let target = PHONES
            .iter()
            .find(|phone| phone.triple == triple)
            .expect("a phone target");
        normal_dependencies(&probe, target)
            .into_iter()
            .map(|(key, entry)| resolve(&workspace, &workspace.root, &key, &entry).0)
            .collect()
    };
    let aarch64 = known_to("aarch64-linux-android");
    let arm = known_to("armv7-linux-androideabi");
    assert!(
        aarch64.contains("exact_triple") && !aarch64.contains("other_triple"),
        "a table named for a target triple is in force for that target and for no other: {aarch64:?}"
    );
    assert!(
        aarch64.contains("optional_one"),
        "an optional dependency counts as linked: {aarch64:?}"
    );
    assert!(
        aarch64.contains("llama-cpp-2") && !aarch64.contains("renamed_one"),
        "a dependency is known by the package it names, not by the name it is given: {aarch64:?}"
    );
    assert!(
        aarch64.contains("all_hold") && !arm.contains("all_hold"),
        "all(..) holds where every part holds and nowhere else: {aarch64:?} and {arm:?}"
    );
    assert!(
        is_not_linked("llama-cpp-sys-2")
            && is_not_linked("candle-core")
            && is_not_linked("ort")
            && !is_not_linked("ortho")
            && !is_not_linked("kr-client"),
        "a model runtime is known by its family, and a name that only begins like one is not"
    );

    // The walk reads the target tables: the desktop sign-in's listener is linked on a desktop and
    // not on a phone, and a walk that took every table, or none, would not show it.
    let (_, desktop) = reached(&workspace, &companion, &DESKTOP);
    assert!(
        desktop.contains("kr-loopback"),
        "a desktop links the sign-in listener, so the walk reads the target tables"
    );

    for phone in &PHONES {
        let (direct, all) = reached(&workspace, &companion, phone);
        let linked: Vec<_> = all.iter().filter(|name| is_not_linked(name)).collect();
        assert!(
            linked.is_empty(),
            "{} links {linked:?}, and a phone runs no model",
            phone.triple
        );
        assert!(
            all.contains("kr-client") && all.len() > direct.len(),
            "{}: the walk follows the crates it finds: {all:?}",
            phone.triple
        );
        assert!(
            !all.contains("kr-loopback"),
            "{}: a phone does not link the desktop sign-in listener",
            phone.triple
        );
    }
}
