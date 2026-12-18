//! The rules that decide what the types of the retained surface accept, held against the release
//! each retained level was cut from.
//!
//! The schema a release generates shows the shape of its types and none of the rules their decoders
//! apply: an identifier refuses a control character in a function its macro calls, a set refuses an
//! order, a right refuses to travel. `kr-protocol-gen --check` compares the shapes. This compares
//! the rules, three ways, and is a regression net and not a proof:
//!
//! * **Sources.** Each rule is a root in [`roots`]. The walker follows everything the root names in
//!   the workspace's crates and digests it, so a change in a helper moves the digest of every root
//!   that reaches the helper. A level records the digests its release had
//!   (`retained/<level>/sources.json`).
//! * **Completeness.** Every type of the surface that carries a rule (a hand-written decoder, a
//!   type-defining macro, a serde attribute that changes how it is read or written), and every
//!   such type a surface type holds, is covered by the items some root followed, or is excluded by
//!   name with a reason.
//! * **Probes.** [`probes::probes`] gives inputs and whether this build accepts each; a level
//!   records what its release did (`retained/<level>/vectors.json`).
//!
//! A difference from a level's record needs a reviewed entry. A [`SAME`] entry says the change
//! leaves what the level accepts as it was and carries the new digest. A `NARROWER` entry
//! (`retained_surface/narrower_table.rs`) is the one kind for a worker input rule that refuses more
//! than the retained release's rule did: it names the rule's root, the helpers the root does not
//! follow, and what reaches the rule from every peer that can send to a worker of this level.
//!
//! The limits of this, which the document on the support window states: a rule in a dependency
//! (serde, uuid, base64), a rule reached through trait dispatch that no path names, a rule applied
//! in a handler that is not a root, an input no probe covers, and the encode side of a type, which
//! the recorded frames and golden pairs show.
//!
//! Run with `KR_RELEASE_TREE=<a checkout of the release's crates>` the same comparison reads that
//! tree's source, which is how a landing checks that the release a level was cut from is the one
//! it names. `record_the_rules_of_the_surface` (ignored by default) writes the records of a level
//! from such a tree.

#![cfg(unix)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use kr_protocol::retained::{RETAINED, RetainedLevel};
use serde_json::{Value, json};

#[path = "retained_surface/compiler.rs"]
mod compiler;
#[path = "retained_surface/compiler_cases.rs"]
mod compiler_cases;
#[path = "retained_surface/condition.rs"]
mod condition;
#[path = "retained_surface/crate_files.rs"]
mod crate_files;
#[path = "retained_surface/held.rs"]
mod held;
#[path = "retained_surface/held_cases.rs"]
mod held_cases;
#[path = "retained_surface/history.rs"]
mod history;
#[path = "retained_surface/history_cases.rs"]
mod history_cases;
#[path = "retained_surface/narrower.rs"]
mod narrower;
#[path = "retained_surface/narrower_cases.rs"]
mod narrower_cases;
#[path = "retained_surface/narrower_page.rs"]
mod narrower_page;
#[path = "retained_surface/narrower_page_cases.rs"]
mod narrower_page_cases;
#[path = "retained_surface/narrower_table.rs"]
mod narrower_table;
#[path = "retained_surface/other_hosts.rs"]
mod other_hosts;
#[path = "retained_surface/other_hosts_cases.rs"]
mod other_hosts_cases;
#[path = "retained_surface/probes.rs"]
mod probes;
// The reader that `kr-protocol-gen` records a level's table of public majors with.
#[path = "../../kr-protocol-gen/src/public_majors.rs"]
mod public_majors;
// The tags of the repository and origin's list, which `kr-protocol-gen` reads the same way.
#[allow(dead_code)]
#[path = "../../kr-protocol-gen/src/releases.rs"]
mod releases;
#[path = "retained_surface/walker.rs"]
mod walker;
#[path = "retained_surface/walker_cases.rs"]
mod walker_cases;

use narrower::{DAEMON_CRATES, Input, LevelRecord, Narrower, RECEIVER_CRATES, check_narrower};
use walker::{Depth, Followed, Tree};

/// The sightings of each release tag that the compiler's readings gave, with a line for each tag read.
const RECORD: &str = include_str!("retained_history_record.txt");

/// A rule of the surface: where it is rooted, and the names it is followed from.
struct Root {
    label: String,
    krate: &'static str,
    names: Vec<String>,
    depth: Depth,
}

fn root(label: &str, krate: &'static str, names: &[&str], depth: Depth) -> Root {
    Root {
        label: label.to_owned(),
        krate,
        names: names.iter().map(|name| (*name).to_owned()).collect(),
        depth,
    }
}

/// The wrappers that carry a rule and that types of the surface hold in their fields, which are no
/// definitions of the schema themselves. `Sentence` is the text of a capability record's reason,
/// which the disclosed checks' answer carries.
const WRAPPERS: &[&str] = &["Nullable", "CanonicalSet", "Sentence"];

/// Types with a rule of their own that are held by a type of the surface and that no root covers,
/// with why.
const EXCLUDED: &[(&str, &str)] = &[];

/// The digest a [`Same`] entry names for a root that is no longer followed, because the rule that
/// made it a root is gone.
const REMOVED: &str = "removed";

/// A change to a rule that a reviewer found leaves what the level accepts as it was: the root, the
/// digest it now has ([`REMOVED`] when the rule is gone), and why.
#[derive(Clone)]
struct Same {
    root: &'static str,
    digest: &'static str,
    reason: &'static str,
}

const SAME: &[Same] = &[
    Same {
        root: "ReleaseState",
        digest: "736a3e259fc69496ba27eb1a32ad267f8a894d03e79341e6040cebc0a0bdfc94",
        reason: "A missing `revocation_unknown` reads as false and false writes no member. \
                 The daemon omits withheld releases at launch and sends true only after a \
                 current-level worker states support on that link. The retained level still \
                 reads and writes the original six members.",
    },
    Same {
        root: "SessionReadResult",
        digest: "2d62f8643b64fbdf8ab926957a0959c608a115291fa5f4781e11c7c4d68b3e37",
        reason: "A member that is absent from the wire unless the worker answered a read of its \
             session while a storage call held the session. A worker of the retained level \
             never writes it, and this build reads a result without it as one given with the \
             session taken, so what that level writes is read as before.",
    },
    Same {
        root: "ParamsValue",
        digest: "23a2a724a2100aa081e9601e24ddd932edfcc421bec7683e89a02a94f2d43dbe",
        reason: "Only the text its `Debug` impl prints changed: it no longer prints the value's \
             size and a prefix of its digest, only that a value is there. The value's decoder \
             and its encoder are as they were, so what the level accepts is read as before.",
    },
    Same {
        root: "Sentence",
        digest: "28ef57ce494ae1e75ce4a2ef15fed7cad5168ebca6c73dfac60e627b7b0a2dba",
        reason: "The rules of a sentence reach the export table through `Sentence::field`, which \
                 looks up a field's class, and the table gained rows: the optional \
                 `worker_program` and `package_version` members of `host.info`, and the three \
                 numbers of a package version. A sentence is read and written as before, since \
                 its decoder and encoder do not read the table; no call composes a sentence from \
                 the new rows, and every earlier row gives the class it gave. `HostInfoResult` \
                 is on no surface of the retained level, so no frame a worker of that level \
                 reads or writes carries either member. A host of the retained level is not \
                 touched by `package_version`: it answers `host.info` without the member, as \
                 every host did before the member existed, and this build reads an answer \
                 without it as one from a host whose release is not known.",
    },
    Same {
        root: "WorkerReady",
        digest: "3b46d829aa8d958f2acb502c1eacef26c0ce5b07a71b646db3fa194ea6b55fba",
        reason: "Two members that are absent from the wire: `gateway_peer_check`, unless a Windows \
                 worker's check of its host finished within its bound, and `start_chain`, unless \
                 the worker held the start of its root shell to a chain, which it does only for a \
                 launch that carried one. A worker of the retained level never writes either, and \
                 this build reads a report without them as a host whose check is not known and as \
                 a start that was not held to a chain, so what that level writes is read as \
                 before. A report that carries either reaches only the daemon of the release that \
                 started the worker, and a daemon of the retained level, which does not retain \
                 this build's level, refuses such a worker at the hello.",
    },
    Same {
        root: "WorkerLaunchSpec",
        digest: "49b972b5f1ac9866340f2159f2f4742e45a21bc8e76a1181bf98ce1ce9901a51",
        reason: "A member that is absent from the wire unless the daemon read the chain of the \
                 directory a session is to start in and sent it to the worker it launched. A \
                 daemon of the retained level never writes it, and this build's worker reads a \
                 specification without it as a start with nothing to compare, which is what that \
                 level's daemon gave. A specification that carries the member is written only by \
                 a daemon of this build, which launches only the worker program of its own \
                 install, so a worker of the retained level never reads one.",
    },
    Same {
        root: "InsertionBegin",
        digest: "a57f9f3da1c6bee8bb787f65e64a9b2705362c16540ddbb6ea06c7af450f777e",
        reason: "A member that is absent from the wire unless the claim is made for the submission \
                 of a prompt, which no worker of the retained level makes. A worker of the \
                 retained level never writes it, so this build's daemon reads that level's claim \
                 as the claim of an offer, which is what that worker made, and this build writes \
                 the claim of an offer without the member, byte for byte what that level reads. \
                 The retained level's daemon does not retain this build's level, so it never \
                 reads a claim that carries it.",
    },
    Same {
        root: "Question",
        digest: "299e0375b4f114d84e9a0e28aa00cec5e6a90df7719e3774c488b85e3873d707",
        reason: "A member that is null, and absent from the wire, for every question but a quiet \
                 item, which no worker of the retained level writes, so this build's daemon reads \
                 that level's questions as before. This build's worker writes the member of an \
                 item in its events and stored records with the address or the name null, and \
                 gives the address or the name only in the answer to a read by an owner device \
                 whose connection offered the capability of the item's form, which no earlier \
                 build offers: every other reader is answered as for an identifier nobody holds, \
                 so no reader of the retained level is given an item of either form. This build \
                 bounds a file item's size where it reads it, and reads its name only as the \
                 cleaner of an offered name makes it, which now also drops the default ignorable \
                 code points; the retained level's workers write no item, so nothing that level \
                 writes is refused more than before. The retained level's daemon does not retain \
                 this build's level, so it exchanges nothing but the hello with this build's \
                 worker.",
    },
    Same {
        root: "AttentionQuestionRecord",
        digest: "4f2d07ebc7466c0d0ddad0e25fe3495f7aa46eeafeea54e6b6d6c5e743250c4c",
        reason: "A member that is absent from the wire unless the question is a quiet item, and a \
                 second that names the item's form, absent unless the daemon asked for it. A \
                 worker of the retained level never writes either, so this build's daemon reads \
                 that level's records as before. This build's worker sets the first in the \
                 record of every item, and the second only for a daemon that asked, which asks \
                 only a worker that states `forwarded.offer/1`; the record goes only to the \
                 daemon that holds the worker, which turns it into an entry of the inbox; no \
                 device is sent the record. The retained level's daemon does not retain this \
                 build's level, so it never reads a record that carries either member.",
    },
    Same {
        root: "AttentionSourcesRequest",
        digest: "ff9a0aaabaae9d727b5491222f3c55651642313aa0bd89fc8a40cad70d393b03",
        reason: "A member that is absent from the wire unless it is true. This build's daemon \
                 writes it only to a worker that states `forwarded.offer/1`, which a worker of \
                 the retained level does not, so that worker is sent the request byte for byte \
                 as it reads it. A worker of this build reads an absent member as false and \
                 names no form. The retained level's daemon does not retain this build's level, \
                 so it never sends a request that carries the member to a worker of this build.",
    },
    Same {
        root: "ForwardedMutation",
        digest: "5d5082371805eb0108bb2fc8fe5a01d84561154d12aae17d65e7410153c80c4d",
        reason: "Two members, each absent from the wire unless it is true. This build's daemon \
                 sets the first only when the caller is an owner device whose connection offered \
                 the item capability and the worker states `forwarded.item-reach/1`, and the \
                 second only when the connection offered the capability of the file form and the \
                 worker states `forwarded.offer/1`. A worker of the retained level states \
                 neither, so every frame to that level is byte for byte what that level reads. \
                 The retained level's daemon does not retain this build's level, so it never \
                 sends a frame that carries either member to a worker of this build.",
    },
    Same {
        root: "ForwardedRequest",
        digest: "db82fb6b64e2dcf4ea91966be5d6aed2a6e1d112e2155514f881f5b1fce776cf",
        reason: "Two members, each absent from the wire unless it is true. This build's daemon \
                 sets the first only when the caller is an owner device whose connection offered \
                 the item capability and the worker states `forwarded.item-reach/1`, and the \
                 second only when the connection offered the capability of the file form and the \
                 worker states `forwarded.offer/1`. A worker of the retained level states \
                 neither, so every frame to that level is byte for byte what that level reads. \
                 The retained level's daemon does not retain this build's level, so it never \
                 sends a frame that carries either member to a worker of this build.",
    },
];

/// The rules of the surface, as the roots the walker follows them from:
///
/// * the rules of every macro that defines items (`macro opaque_id`): what its body does with its
///   arguments, helpers included, and none of its calls;
/// * every type of the surface that carries a rule of its own (a hand-written decoder, a macro
///   that defines it, a serde attribute that changes how it is read or written), by name: its
///   definition, what its macro and its attributes name, and its trait impls with everything they
///   call. A type added to the surface has no record and is not a difference; one that changes is;
/// * the wrappers such types are held in;
/// * the rules that are methods or modules (`ActionTarget::validate`, `worker_rights`);
/// * the limits every frame is read under;
/// * the rules a worker applies to what it receives, digested alone.
fn roots(tree: &Tree) -> Vec<Root> {
    let mut roots = Vec::new();
    for name in tree.called_macros("kr_protocol").expect("the macros") {
        roots.push(root(
            &format!("macro {name}"),
            "kr_protocol",
            &[&format!("macro:{name}")],
            Depth::Everything,
        ));
    }
    for name in WRAPPERS {
        roots.push(root(name, "kr_protocol", &[name], Depth::Rules));
    }
    for name in tree.rule_bearing_surface_types() {
        roots.push(root(&name, "kr_protocol", &[&name], Depth::Rules));
    }
    for (label, names) in [
        (
            "the rights beside a forwarded mutation",
            vec!["worker_rights"],
        ),
        ("ActionTarget::validate", vec!["ActionTarget::validate"]),
        ("Dimensions::validate", vec!["Dimensions::validate"]),
        (
            "CallerToken::is_well_formed",
            vec!["CallerToken::is_well_formed", "CALLER_TOKEN_BYTES"],
        ),
        ("RevisionReach::is_host", vec!["RevisionReach::is_host"]),
    ] {
        roots.push(root(label, "kr_protocol", &names, Depth::Everything));
    }
    roots.push(root(
        "the limits of every frame",
        "kr_cbor",
        &["Limits"],
        Depth::Everything,
    ));
    roots.push(root(
        "the attention text a worker serves",
        "kr_worker",
        &["texts"],
        Depth::Alone,
    ));
    roots.push(root(
        "the envelope a worker checks",
        "kr_worker",
        &["check_envelope"],
        Depth::Alone,
    ));
    // The rule that refuses a resource named on a plugin action. The root is the function alone, so
    // no digest binds where it is called or on which actions. Two cases of `kr-worker`'s
    // `agent_service` test fail when the call is removed:
    // `a_resource_named_on_an_action_that_answers_no_request_is_refused_before_its_marker` and
    // `a_resource_named_on_a_presentation_action_is_refused_by_the_rule_before_its_route`.
    roots.push(root(
        "the resource a plugin action names",
        "kr_worker",
        &["Broker::check_resource_named"],
        Depth::Alone,
    ));
    roots
}

/// The labels of the roots that are the rules a worker applies to what it receives.
const WORKER_INPUT_ROOTS: &[&str] = &["the envelope a worker checks"];

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The tree whose source is read: the release named by `KR_RELEASE_TREE`, else this checkout.
fn tree() -> Tree {
    let root = std::env::var_os("KR_RELEASE_TREE").map_or_else(repository, PathBuf::from);
    Tree::at(&root).unwrap_or_else(|error| panic!("{}: {error}", root.display()))
}

fn follow_all(tree: &Tree) -> BTreeMap<String, Followed> {
    roots(tree)
        .into_iter()
        .map(|root| {
            let names: Vec<&str> = root.names.iter().map(String::as_str).collect();
            let followed = tree
                .follow_with(root.krate, &names, root.depth)
                .unwrap_or_else(|error| panic!("{}: {error}", root.label));
            (root.label, followed)
        })
        .collect()
}

fn level_directory(level: &RetainedLevel) -> PathBuf {
    repository()
        .join("crates/kr-protocol/retained")
        .join(level.level.to_string())
}

fn read_record(level: &RetainedLevel, name: &str) -> Value {
    let path = level_directory(level).join(name);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// The problems of the rules this tree follows, against the records of the retained levels.
///
/// A difference from a record is excused by a [`Same`] entry or by a [`Narrower`] that names the
/// root and the digest. The own-tree check that a `Same` entry matches a digest now is made only
/// where `own_tree` says the tree read is this checkout. A `Narrower`'s own staleness is checked by
/// [`check_narrower`].
fn compare_with_records(
    retained: &[LevelRecord],
    followed: &BTreeMap<String, Followed>,
    same: &[Same],
    narrower: &[Narrower],
    own_tree: bool,
) -> Vec<String> {
    let excused = |root: &str, digest: &str| {
        same.iter()
            .any(|entry| entry.root == root && entry.digest == digest)
            || narrower
                .iter()
                .any(|entry| entry.root == root && entry.digest == digest)
    };
    let mut problems = Vec::new();
    for level in retained {
        let recorded = level.roots;
        // A rule the previous release had that this tree does not follow any more (a decoder
        // written by hand that a derive replaced, a type renamed) is a change in what is accepted
        // unless a reviewer says otherwise.
        for label in recorded.keys() {
            if !followed.contains_key(label.as_str()) && !excused(label, REMOVED) {
                problems.push(format!(
                    "level {}: {label} had a rule recorded and this tree follows none",
                    level.level
                ));
            }
        }
        for (label, now) in followed {
            let Some(before) = recorded.get(label.as_str()) else {
                // A type the previous release's surface held without a rule of its own, and that
                // has one now, accepts what it did not before. A type or a macro the surface did
                // not hold is not a difference from it.
                if (level.surface_defines)(label) && !excused(label, &now.digest) {
                    problems.push(format!(
                        "level {}: {label} is a type of the surface that had no rule of its own and has one now (digest {})",
                        level.level, now.digest
                    ));
                }
                continue;
            };
            let before_digest = before["digest"].as_str().unwrap_or_default();
            if before_digest != now.digest && !excused(label, &now.digest) {
                let names: BTreeSet<&str> = before_items(&recorded[label.as_str()])
                    .into_iter()
                    .collect();
                let now_names: BTreeSet<&str> = now.items.iter().map(String::as_str).collect();
                problems.push(format!(
                    "level {}: what {label} names changed (digest {} now, {before_digest} recorded); items only recorded: {:?}; items only now: {:?}",
                    level.level,
                    now.digest,
                    names.difference(&now_names).collect::<Vec<_>>(),
                    now_names.difference(&names).collect::<Vec<_>>(),
                ));
            }
        }
    }
    // An entry carries this checkout's digest of a root, so it is held to this checkout and not to
    // a release's tree, whose digests are the recorded ones.
    for entry in same.iter().filter(|_| own_tree) {
        let now = followed.get(entry.root);
        let matches = match now {
            Some(now) => now.digest == entry.digest,
            None => entry.digest == REMOVED,
        };
        if !matches {
            problems.push(format!(
                "a Same entry for {} matches no digest now ({})",
                entry.root, entry.reason
            ));
        }
    }
    problems
}

/// The digests of the rules are the ones the previous release had, or a reviewer says the change
/// leaves what it accepted as it was, or says the rule refuses more.
#[test]
fn the_rules_of_the_surface_are_the_ones_the_previous_release_had() {
    let followed = follow_all(&tree());
    let own_tree = std::env::var_os("KR_RELEASE_TREE").is_none();
    let records = level_records();
    let problems = compare_with_records(
        &records.levels(),
        &followed,
        SAME,
        narrower_table::NARROWER,
        own_tree,
    );
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// Whether a level's surface defines a type of a name.
type Defines = Box<dyn Fn(&str) -> bool>;

/// What the retained levels recorded, read once.
struct Records {
    levels: Vec<String>,
    roots: Vec<Value>,
    /// Whether each level's surface defines a type of that name.
    defines: Vec<Defines>,
}

fn level_records() -> Records {
    Records {
        levels: RETAINED
            .iter()
            .map(|level| level.level.to_string())
            .collect(),
        roots: RETAINED
            .iter()
            .map(|level| read_record(level, "sources.json"))
            .collect(),
        defines: RETAINED
            .iter()
            .map(|level| {
                Box::new(move |label: &str| level.surface().definition(label).is_some()) as Defines
            })
            .collect(),
    }
}

impl Records {
    fn levels(&self) -> Vec<LevelRecord<'_>> {
        self.levels
            .iter()
            .zip(&self.roots)
            .zip(&self.defines)
            .map(|((name, record), defines)| LevelRecord {
                level: name,
                roots: record["roots"].as_object().expect("a record of roots"),
                surface_defines: defines.as_ref(),
            })
            .collect()
    }
}

/// The entries of the narrower table, held against this checkout, or against the release tree that
/// `KR_RELEASE_TREE` names.
#[test]
fn the_entries_of_the_narrower_table_hold() {
    let current = Tree::at(&repository()).expect("this checkout");
    let release = std::env::var_os("KR_RELEASE_TREE")
        .map(|root| Tree::at(Path::new(&root)).expect("the release's tree"));
    let roots = roots(&current);
    let records = level_records();
    let levels = records.levels();
    let input = Input {
        entries: narrower_table::NARROWER,
        roots: &roots,
        worker_input_roots: WORKER_INPUT_ROOTS,
        receiver_crates: RECEIVER_CRATES,
        daemon_crates: DAEMON_CRATES,
        peer_classes: narrower::PEER_CLASSES,
        this_level: &kr_protocol::update::THIS_LEVEL.to_string(),
        frozen: repository()
            .join("crates/kr-protocol/retained/PUBLIC_FREEZE")
            .exists(),
        same: SAME,
        retained: &levels,
        current: &current,
        release: release.as_ref().map(|tree| tree as &dyn narrower::Reader),
    };
    let problems = check_narrower(&input);
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// The launch surface event adds no retained entry and no narrower entry: a notification payload
/// is cut from no retained root, and no refusal changed.
#[test]
fn the_launch_surface_event_adds_no_retained_or_narrower_entry() {
    if let Err(findings) = kr_protocol::retained::check() {
        let finding = findings.join("\n");
        panic!("the retained check reports a finding for the launch surface event: {finding}");
    }
    for entry in narrower_table::NARROWER {
        let texts = [
            entry.root,
            entry.refuses,
            entry.rest,
            entry.registry,
            entry.unreached,
        ];
        let named = texts.iter().chain(entry.searched.iter()).any(|text| {
            text.contains("LaunchSurfaceChanged") || text.contains("launch.surface.changed")
        });
        assert!(!named, "NARROWER names the launch surface event");
    }
}

/// The root and the helpers of each entry are, in every release at the entry's level, what the
/// entry names. Run by `scripts/check-narrower-entries.sh`, which lists the releases in the file
/// `KR_LEVEL_RELEASES` names: it extracts the crates the rules are made of from each of them.
#[test]
#[ignore = "reads every release at the level; run by scripts/check-narrower-entries.sh"]
fn narrower_rules_are_in_every_release_of_their_level() {
    let list = std::env::var_os("KR_LEVEL_RELEASES")
        .expect("KR_LEVEL_RELEASES is not set: run scripts/check-narrower-entries.sh");
    let text = std::fs::read_to_string(&list)
        .unwrap_or_else(|error| panic!("{}: {error}", Path::new(&list).display()));
    let listed = held::parse_list(&text).unwrap_or_else(|error| panic!("{error}"));
    let entries = narrower_table::NARROWER;
    let current = Tree::at(&repository()).expect("this checkout");
    let roots = roots(&current);
    let work = tempfile::tempdir().expect("a folder for the releases");
    let found = held::hold_releases(
        entries,
        &roots,
        &listed,
        &held::Git::new(repository()),
        work.path(),
    )
    .unwrap_or_else(|error| panic!("{error}"));
    println!(
        "narrower: {} entries, {} releases read",
        found.entries, found.releases
    );
    let problems = found.problems;
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// The senders of each entry at every release below its level are the ones the entry lists. Run by
/// hand: it extracts every release tag, which takes minutes.
#[test]
#[ignore = "reads every release tag below the level of each entry"]
fn the_senders_of_each_entry_at_each_release() {
    let record = compiler::Record::parse(RECORD).expect("the record of the compiler's readings");
    for entry in narrower_table::NARROWER {
        print_this_checkouts_sightings();
        let started = std::time::Instant::now();
        let (expected, snapshots) = history::read_history(
            &repository(),
            entry,
            &|tagged| record.sightings(&tagged.tag),
            &|_| {},
        )
        .unwrap_or_else(|error| panic!("{}: {error}", entry.root));
        println!(
            "read {} releases for {} in {:?}",
            snapshots.len(),
            entry.root,
            started.elapsed()
        );
        let report = history::audit_tags(entry, &expected, &snapshots);
        history::print_report(&report);
        assert!(report.problems.is_empty(), "{}", report.problems.join("\n"));
    }
}

/// What the companion's page sends of the resource a plugin action names, at every release tag
/// below this build's level, is the table's. Run by hand: it extracts the apps of every release
/// tag, which takes minutes.
#[test]
#[ignore = "reads every release tag below this build's level"]
fn the_resource_senders_at_each_release() {
    let started = std::time::Instant::now();
    let (expected, snapshots) =
        narrower_page::read_page_history(&repository(), kr_protocol::update::THIS_LEVEL, &|_| {})
            .unwrap_or_else(|error| panic!("{error}"));
    println!(
        "read {} releases of the page in {:?}",
        snapshots.len(),
        started.elapsed()
    );
    let report = narrower_page::audit_page(&expected, &snapshots, &narrower_page::PAGE);
    narrower_page::print_page_report(&report);
    assert!(report.problems.is_empty(), "{}", report.problems.join("\n"));
}

/// What the compiler finds in this checkout, by class of crate, and how long it takes.
fn print_this_checkouts_sightings() {
    let started = std::time::Instant::now();
    let sightings = compiler::read_checkout(&repository())
        .unwrap_or_else(|problems| panic!("the reading is refused:\n{}", problems.join("\n")));
    println!(
        "this checkout: {} sightings in {:?}",
        sightings.len(),
        started.elapsed()
    );
    for sighting in &sightings {
        let class = if RECEIVER_CRATES.contains(&sighting.krate.as_str()) {
            "receiver"
        } else if DAEMON_CRATES.contains(&sighting.krate.as_str()) {
            "daemon"
        } else {
            "client"
        };
        println!(
            "  {class} {}::{} {:?}",
            sighting.krate, sighting.name, sighting.kinds
        );
    }
}

fn before_items(record: &Value) -> Vec<&str> {
    record["followed"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

/// The table of public majors a level recorded is the one in the tree of its release.
///
/// Unlike the records above, which this checkout is held to whatever tree is read, a table may
/// legitimately differ in this checkout (a major replaced since), so this runs where the release's
/// own tree is named: a landing sets `KR_RELEASE_TREE`. The tree's package version says which
/// retained level it is the release of, and that level's record is compared whole, digest
/// included, with the table read out of the tree's `hello.rs`; for a tree whose source lists no
/// table the record is the one major its protocol version names. A tree that is no retained
/// level's release is a failure.
#[test]
fn the_table_of_public_majors_a_level_recorded_is_the_one_in_its_release_tree() {
    let Some(root) = std::env::var_os("KR_RELEASE_TREE") else {
        return;
    };
    let root = Path::new(&root);
    let source = std::fs::read_to_string(root.join("crates/kr-protocol/src/hello.rs"))
        .unwrap_or_else(|error| panic!("hello.rs of the release tree: {error}"));
    let expected = match public_majors::record_of(&source)
        .unwrap_or_else(|error| panic!("the table in the release tree: {error}"))
    {
        Some(record) => record,
        None => public_majors::record_without_a_table(&source)
            .unwrap_or_else(|error| panic!("the release tree lists no table: {error}")),
    };
    let package: Value = serde_json::from_str(
        &std::fs::read_to_string(root.join("packages/protocol/package.json"))
            .unwrap_or_else(|error| panic!("the release tree's package: {error}")),
    )
    .expect("a package manifest");
    let version = package["version"].as_str().expect("a package version");
    let numbers: Vec<u16> = version
        .split('.')
        .map(|part| part.parse().expect("a number"))
        .collect();
    let level = kr_protocol::update::CompatibilityLevel::of(
        kr_protocol::hello::PackageVersion::new(numbers[0], numbers[1], numbers[2]),
    );
    let retained = RETAINED
        .iter()
        .find(|retained| retained.level == level)
        .unwrap_or_else(|| {
            panic!("the release tree is {version}, and no retained level is {level}")
        });
    assert_eq!(
        retained.public_majors,
        Some(expected.as_str()),
        "level {level}: recorded against the release tree"
    );
}

/// A limit may be added and may not change or go.
#[test]
fn a_limit_the_previous_release_had_is_the_one_this_build_has() {
    let now = tree().limits("kr_protocol").expect("limits");
    let mut problems = Vec::new();
    for level in &RETAINED {
        let recorded = read_record(level, "limits.json");
        for (name, before) in recorded.as_object().expect("a record of limits") {
            match now.get(name) {
                None => problems.push(format!("level {}: limit {name} is gone", level.level)),
                Some(text) if Some(text.as_str()) != before.as_str() => {
                    problems.push(format!("level {}: limit {name} is now {text}", level.level));
                }
                Some(_) => {}
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// The probes come out as the previous release's did.
#[test]
fn the_probes_are_answered_as_the_previous_release_answered_them() {
    let now = probes::probes();
    let mut problems = Vec::new();
    for level in &RETAINED {
        let recorded = read_record(level, "vectors.json");
        let recorded = recorded.as_object().expect("a record of probes");
        for (label, accepted) in &now {
            match recorded.get(*label).and_then(Value::as_bool) {
                Some(before) if before == *accepted => {}
                Some(before) => problems.push(format!(
                    "level {}: \"{label}\" was {} and is {}",
                    level.level,
                    answer(before),
                    answer(*accepted)
                )),
                // A probe added after the level was kept has no answer from it; it is compared from
                // the next level.
                None => {}
            }
        }
        for label in recorded.keys() {
            if !now.iter().any(|(name, _)| name == label) {
                problems.push(format!(
                    "level {}: the probe \"{label}\" is gone",
                    level.level
                ));
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

fn answer(accepted: bool) -> &'static str {
    if accepted { "accepted" } else { "refused" }
}

/// Every type with a rule that a type of the surface holds is covered by a root or excluded by name.
///
/// The types of the surface that carry a rule are roots by construction. What this finds is a
/// wrapper or a helper type that a surface type holds in a field, which is no definition of the
/// schema itself and so would be missed: `Nullable` and `CanonicalSet` are such.
#[test]
fn every_type_with_a_rule_that_the_surface_holds_is_covered() {
    let tree = tree();
    let with_rules = tree
        .types_with_rules("kr_protocol")
        .expect("the types with rules");
    let surface = kr_protocol::retained::current();
    let held = tree
        .held_by("kr_protocol", surface.names().map(str::to_owned).collect())
        .expect("what the surface types hold");
    let covered: BTreeSet<String> = roots(&tree)
        .iter()
        .flat_map(|root| root.names.iter().cloned())
        .collect();
    let mut uncovered = Vec::new();
    for name in &held {
        let Some(why) = with_rules.get(name) else {
            continue;
        };
        let in_surface = surface.definition(name).is_some();
        if in_surface
            || covered.contains(name)
            || EXCLUDED.iter().any(|(excluded, _)| excluded == name)
        {
            continue;
        }
        uncovered.push(format!("{name} ({why})"));
    }
    assert!(
        uncovered.is_empty(),
        "types with a rule that a type of the surface holds and that no root covers; add a root or an exclusion with a reason:\n{}",
        uncovered.join("\n")
    );
    for (name, reason) in EXCLUDED {
        assert!(!reason.is_empty(), "the exclusion of {name} needs a reason");
        assert!(
            held.contains(*name),
            "{name} is excluded and no type of the surface holds it"
        );
    }
    for name in WRAPPERS {
        assert!(
            held.contains(*name),
            "{name} is a wrapper root and no type of the surface holds it"
        );
    }
}

/// Writes the records of a level from a checkout of the release it was cut from. Run with
/// `KR_RELEASE_TREE` set to that checkout and `--ignored`.
#[test]
#[ignore = "writes the records of a retained level; run by hand against a checkout of its release"]
fn record_the_rules_of_the_surface() {
    let release =
        std::env::var_os("KR_RELEASE_TREE").expect("KR_RELEASE_TREE names the release's checkout");
    let released = Tree::at(Path::new(&release)).expect("the release's tree");
    let in_release = follow_all(&released);
    // The probes are answered by this checkout's code, so the rules it holds must be the
    // release's: every root must digest the same in both.
    let here = follow_all(&Tree::at(&repository()).expect("this checkout"));
    for (label, followed) in &in_release {
        let (now, then): (BTreeSet<&String>, BTreeSet<&String>) = (
            here[label].items.iter().collect(),
            followed.items.iter().collect(),
        );
        assert_eq!(
            here[label].digest,
            followed.digest,
            "{label} differs between this checkout and the release, so the probes would not be the \
             release's; items only here: {:?}; items only there: {:?}",
            now.difference(&then).collect::<Vec<_>>(),
            then.difference(&now).collect::<Vec<_>>()
        );
    }
    for level in &RETAINED {
        let directory = level_directory(level);
        let roots: serde_json::Map<String, Value> = in_release
            .iter()
            .map(|(label, followed)| {
                (
                    label.clone(),
                    json!({ "digest": followed.digest, "followed": followed.items }),
                )
            })
            .collect();
        write(&directory.join("sources.json"), &json!({ "roots": roots }));
        let limits: serde_json::Map<String, Value> = released
            .limits("kr_protocol")
            .expect("limits")
            .into_iter()
            .map(|(name, text)| (name, Value::String(text)))
            .collect();
        write(&directory.join("limits.json"), &Value::Object(limits));
        let vectors: serde_json::Map<String, Value> = probes::probes()
            .into_iter()
            .map(|(label, accepted)| (label.to_owned(), Value::Bool(accepted)))
            .collect();
        write(&directory.join("vectors.json"), &Value::Object(vectors));
    }
}

fn write(path: &Path, value: &Value) {
    let mut text = serde_json::to_string_pretty(value).expect("text");
    text.push('\n');
    std::fs::write(path, text).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    println!("wrote {}", path.display());
}

/// A change inside a helper that a rule calls moves the digest of the rule: the walker follows the
/// control-character check an identifier macro calls, and a changed check is a changed digest.
#[test]
fn a_change_inside_a_helper_a_rule_calls_moves_its_digest() {
    let copy = tempfile::tempdir().expect("a temporary directory");
    copy_crates(
        &repository(),
        copy.path(),
        &["kr-protocol", "kr-cbor", "kr-worker"],
    );
    let before = Tree::at(copy.path())
        .expect("the copy")
        .follow("kr_protocol", &["opaque_id"])
        .expect("followed");
    assert!(
        before
            .items
            .iter()
            .any(|item| item.ends_with(": validate_opaque_id")),
        "the helper the macro calls is followed: {:?}",
        before.items
    );
    // The control-character check of the helper, loosened.
    let ids = copy.path().join("crates/kr-protocol/src/ids.rs");
    let text = std::fs::read_to_string(&ids).expect("ids.rs");
    let loosened = text.replace(
        "value.chars().any(char::is_control)",
        "value.chars().any(|c| c == '\\u{0}')",
    );
    assert_ne!(text, loosened, "the check is where this test expects it");
    std::fs::write(&ids, loosened).expect("write");
    let after = Tree::at(copy.path())
        .expect("the changed copy")
        .follow("kr_protocol", &["opaque_id"])
        .expect("followed");
    assert_ne!(before.digest, after.digest);
    // The control: the same two trees, digested at the macro alone, are the same. Without the walk
    // the change would pass unseen.
    let alone = |root: &Path| {
        Tree::at(root)
            .expect("a tree")
            .follow_with("kr_protocol", &["macro:opaque_id"], Depth::Alone)
            .expect("digested")
            .digest
    };
    let untouched = tempfile::tempdir().expect("a temporary directory");
    copy_crates(
        &repository(),
        untouched.path(),
        &["kr-protocol", "kr-cbor", "kr-worker"],
    );
    assert_eq!(
        alone(untouched.path()),
        alone(copy.path()),
        "the macro alone does not show the change"
    );

    // A comment and the layout around it move nothing.
    let text = std::fs::read_to_string(&ids).expect("ids.rs");
    std::fs::write(
        &ids,
        format!(
            "// a note\n{}\n\n",
            text.replace("fn validate_opaque_id", "fn   validate_opaque_id")
        ),
    )
    .expect("write");
    let reworded = Tree::at(copy.path())
        .expect("the reworded copy")
        .follow("kr_protocol", &["opaque_id"])
        .expect("followed");
    assert_eq!(after.digest, reworded.digest);
}

/// A path through another crate of the workspace that cannot be followed is an error, never
/// skipped.
#[test]
fn a_name_behind_another_crate_that_cannot_be_followed_is_an_error() {
    let copy = tempfile::tempdir().expect("a temporary directory");
    copy_crates(
        &repository(),
        copy.path(),
        &["kr-protocol", "kr-cbor", "kr-worker"],
    );
    let ids = copy.path().join("crates/kr-protocol/src/ids.rs");
    let text = std::fs::read_to_string(&ids).expect("ids.rs");
    std::fs::write(
        &ids,
        text.replace(
            "fn validate_opaque_id(value: &str, limit: usize) -> Result<(), OpaqueIdError> {",
            "fn validate_opaque_id(value: &str, limit: usize) -> Result<(), OpaqueIdError> {\n    let _ = kr_cbor::nothing_of_this_name();",
        ),
    )
    .expect("write");
    let error = Tree::at(copy.path())
        .expect("the copy")
        .follow("kr_protocol", &["opaque_id"])
        .err()
        .expect("an error")
        .to_string();
    assert!(error.contains("kr_cbor::nothing_of_this_name"), "{error}");
}

/// The same holds for a path written inside a serde attribute: it names another crate of the
/// workspace, and is followed there or is an error.
#[test]
fn a_serde_path_behind_another_crate_that_cannot_be_followed_is_an_error() {
    let copy = tempfile::tempdir().expect("a temporary directory");
    copy_crates(
        &repository(),
        copy.path(),
        &["kr-protocol", "kr-cbor", "kr-worker"],
    );
    let local = copy.path().join("crates/kr-protocol/src/local.rs");
    let text = std::fs::read_to_string(&local).expect("local.rs");
    let changed = text.replacen(
        "#[serde(with = \"worker_rights\")]",
        "#[serde(with = \"kr_cbor::nothing_of_this_name\")]",
        1,
    );
    assert_ne!(text, changed, "the attribute is where this test expects it");
    std::fs::write(&local, changed).expect("write");
    let error = Tree::at(copy.path())
        .expect("the copy")
        .follow("kr_protocol", &["ForwardedMutation"])
        .err()
        .expect("an error")
        .to_string();
    assert!(error.contains("kr_cbor::nothing_of_this_name"), "{error}");
}

/// Copies the named crates, and the repository's root manifest with just those as its members, so
/// that what the crates inherit from the workspace still resolves.
fn copy_crates(from: &Path, to: &Path, crates: &[&str]) {
    let mut root: toml::Table = std::fs::read_to_string(from.join("Cargo.toml"))
        .expect("the root manifest")
        .parse()
        .expect("a manifest");
    let members: Vec<toml::Value> = crates
        .iter()
        .map(|name| toml::Value::String(format!("crates/{name}")))
        .collect();
    let workspace = root
        .get_mut("workspace")
        .and_then(toml::Value::as_table_mut)
        .expect("a workspace");
    workspace.insert("members".to_owned(), toml::Value::Array(members));
    workspace.remove("exclude");
    std::fs::create_dir_all(to).expect("a directory");
    std::fs::write(
        to.join("Cargo.toml"),
        toml::to_string(&root).expect("a manifest"),
    )
    .expect("the root manifest");
    // Cargo loads the manifest of every path dependency too: the other crates of the repository
    // are there as manifests with an empty source file.
    for folder in ["crates", "apps", "tests"] {
        stub_manifests(from, to, &from.join(folder));
    }
    for name in crates {
        let source = from.join("crates").join(name);
        copy_directory(
            &source.join("src"),
            &to.join("crates").join(name).join("src"),
        );
    }
}

/// Copies the manifests found under `folder`, each with an empty library or main source file where
/// the crate has one.
fn stub_manifests(from: &Path, to: &Path, folder: &Path) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    for entry in entries {
        let path = entry.expect("an entry").path();
        if !path.is_dir() {
            continue;
        }
        let relative = path.strip_prefix(from).expect("under the repository");
        if path.join("Cargo.toml").is_file() {
            let target = to.join(relative);
            std::fs::create_dir_all(target.join("src")).expect("a directory");
            std::fs::copy(path.join("Cargo.toml"), target.join("Cargo.toml"))
                .expect("the manifest");
            for source in ["lib.rs", "main.rs"] {
                if path.join("src").join(source).is_file() {
                    std::fs::write(target.join("src").join(source), "").expect("a file");
                }
            }
        }
        stub_manifests(from, to, &path);
    }
}

fn copy_directory(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("a directory");
    for entry in std::fs::read_dir(from).expect("a directory") {
        let entry = entry.expect("an entry");
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_directory(&entry.path(), &target);
        } else if entry
            .path()
            .extension()
            .is_some_and(|extension| extension == "rs")
        {
            std::fs::copy(entry.path(), &target).expect("a file");
        }
    }
}
