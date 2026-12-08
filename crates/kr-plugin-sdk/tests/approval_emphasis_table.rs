//! The table of the answers the phone may draw strongly, held to the packages this repository ships.
//!
//! The phone draws ONE answer of an approval with the strong look: the one that allows this one
//! request, with the plain refusal beside it. It does so only for a package whose digest the table
//! names, and only for a request method the table lists under that digest
//! (`apps/companion/src/mobile/approval-emphasis/answers.json`). The key is the package's digest as
//! the host computes it, so a new version of a package, whatever it does with its decision names,
//! gets no strong look until a person reads this table again. This case is that reading: it fails
//! for a bundled package that the table does not name, for an entry whose digest is not the
//! package's, for an answer that the upstream's own pinned response schema does not show to be
//! the single-request approval or the plain refusal, and for a method that the table lists with a
//! request that carries a member nobody has read: the answer's strength rests on what the request
//! can ask for, as much as on what the response can say.
//!
//! The Codex file-change method is not in the table. Its request can carry `grantRoot`, which the
//! pinned request schema describes as the agent asking for writes under a root for the rest of the
//! session, and says that it is unclear whether the agent honours it. A strong `accept` for that
//! method needs a pinned fixture, or the upstream's source, that shows what `accept` does with
//! `grantRoot`; until one is pinned the method stays out of the table.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use kr_plugin_sdk::package::MANIFEST_FILE;
use kr_plugin_sdk::validate::validate_package_directory;
use kr_protocol::scalars::to_base64url;
use serde_json::Value;

const TABLE: &str = "apps/companion/src/mobile/approval-emphasis/answers.json";
const BUNDLED: &str = "bundled-plugins/targets/packages";
const RELEASED: &str = "fixtures/plugins/released";

/// One approval method of one upstream, what the upstream's own pinned response schema says each wire
/// value of its answer does, and which members of its pinned request were read. The lists are written
/// here, by a person reading those schemas; the case checks that every value in them is a member of
/// the schema's own enumeration, and that every member of the request's parameters is one that was
/// read, so a change of either schema breaks the case.
struct Upstream {
    /// The name of the package that speaks for this upstream.
    package: &'static str,
    /// The method of the request, as the decoding names it: the upstream's own name for it.
    method: &'static str,
    /// The pinned schema of the response, from the repository's root.
    schema: &'static str,
    /// The pinned schema that holds the request's parameters, from the repository's root, and the
    /// name of the definition of this method's parameters in it.
    request_schema: &'static str,
    request_parameters: &'static str,
    /// Each member of the request's parameters that was read, with the reason that it does not widen
    /// what the single-request answer grants. A member that is not here fails the case until it is.
    reviewed_members: &'static [(&'static str, &'static str)],
    /// Values that approve this one request and nothing wider.
    single_request: &'static [&'static str],
    /// Values that approve more than this request: the session, a policy, a prefix.
    wider: &'static [&'static str],
    /// Values that refuse this request and leave the agent's turn running.
    plain_refusal: &'static [&'static str],
    /// Values that refuse this request and also stop the agent's turn.
    stopping_refusal: &'static [&'static str],
}

const UPSTREAMS: &[Upstream] = &[
    // The command's response schema offers `accept` ("User approved the command."),
    // `acceptForSession`, two amendments that approve future commands, `decline` ("The agent will
    // continue the turn.") and `cancel` ("The turn will also be immediately interrupted.").
    Upstream {
        package: "codex",
        method: "item/commandExecution/requestApproval",
        schema: "tests/support/codex-stand-in/schemas/CommandExecutionRequestApprovalResponse.json",
        request_schema: "tests/support/codex-stand-in/schemas/ServerRequest.json",
        request_parameters: "CommandExecutionRequestApprovalParams",
        reviewed_members: &[
            (
                "approvalId",
                "names the one callback that the answer settles; a subcommand's approval is a callback of its own",
            ),
            (
                "command",
                "the command under review, which the person reads",
            ),
            (
                "commandActions",
                "the best-effort parse of the command, for display",
            ),
            ("cwd", "the folder the command runs in, for display"),
            ("environmentId", "the environment the command runs in"),
            ("itemId", "names the item under review"),
            (
                "kind",
                "tells a command from input sent to a terminal; the answer settles the one request of either kind",
            ),
            (
                "networkApprovalContext",
                "names the host and protocol of a network prompt; `accept` is one approval, and the answers that last are `acceptForSession` and the amendments",
            ),
            (
                "proposedExecpolicyAmendment",
                "a proposal that only the `acceptWithExecpolicyAmendment` answer takes up",
            ),
            (
                "proposedNetworkPolicyAmendments",
                "proposals that only the `applyNetworkPolicyAmendment` answer takes up",
            ),
            ("reason", "words that explain the request, for display"),
            ("startedAtMs", "when the request began"),
            ("threadId", "names the thread of the request"),
            ("turnId", "names the turn of the request"),
        ],
        single_request: &["accept"],
        wider: &[
            "acceptForSession",
            "acceptWithExecpolicyAmendment",
            "applyNetworkPolicyAmendment",
        ],
        plain_refusal: &["decline"],
        stopping_refusal: &["cancel"],
    },
];

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read_json(path: &Path) -> Value {
    let bytes =
        std::fs::read(path).unwrap_or_else(|error| panic!("{} reads: {error}", path.display()));
    serde_json::from_slice(&bytes)
        .unwrap_or_else(|error| panic!("{} is JSON: {error}", path.display()))
}

/// The sub-folders of `path`, in a fixed order.
fn folders(path: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(path)
        .unwrap_or_else(|error| panic!("{} lists: {error}", path.display()))
        .map(|entry| entry.expect("a directory entry reads").path())
        .filter(|entry| entry.is_dir())
        .collect();
    found.sort();
    found
}

/// Every package folder under `packages`, laid out as publisher, name and version, in a fixed order.
fn package_folders(packages: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for publisher in folders(packages) {
        for name in folders(&publisher) {
            for version in folders(&name) {
                if version.join(MANIFEST_FILE).is_file() {
                    found.push(version);
                }
            }
        }
    }
    found
}

/// The package's digest in the wire's form: the digest of its manifest file, which the host's own
/// package check computes, written the way the protocol's JSON writes a digest.
fn package_digest(label: &str, folder: &Path) -> String {
    let validated = validate_package_directory(folder);
    assert!(
        validated.report.is_valid(),
        "{label}: the package does not pass the host's package check: {:?}",
        validated.report.findings
    );
    let package = validated
        .package
        .expect("a package that passes the check is read");
    let manifest = package
        .files
        .iter()
        .find(|file| file.path.as_str() == MANIFEST_FILE)
        .unwrap_or_else(|| panic!("{label}: the package holds no manifest"));
    to_base64url(manifest.digest.as_bytes())
}

/// The names the package's manifest offers a person for an approval.
fn offered_names(manifest: &Value) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for action in manifest["actions"].as_array().into_iter().flatten() {
        if action["implementation"]["type"] != "decision_destination" {
            continue;
        }
        let Some(decision) = action["implementation"]["decision"].as_str() else {
            continue;
        };
        for parameter in action["parameters"]["parameters"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if parameter["name"] == decision && parameter["kind"]["type"] == "choice" {
                for choice in parameter["kind"]["choices"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    names.extend(choice["id"].as_str().map(str::to_owned));
                }
            }
        }
    }
    names
}

/// The values the schema offers for the decision: each string constant, and the member name of each
/// variant that is an object.
fn schema_values(path: &Path) -> BTreeSet<String> {
    let schema = read_json(path);
    let reference = schema["properties"]["decision"]["$ref"]
        .as_str()
        .unwrap_or_else(|| panic!("{} gives its decision a definition", path.display()));
    let definition = reference
        .rsplit('/')
        .next()
        .expect("a reference has a last part");
    let variants = schema["definitions"][definition]["oneOf"]
        .as_array()
        .unwrap_or_else(|| panic!("{} offers its decision as a choice", path.display()));
    let mut values = BTreeSet::new();
    for variant in variants {
        for constant in variant["enum"].as_array().into_iter().flatten() {
            values.extend(constant.as_str().map(str::to_owned));
        }
        if let Some(members) = variant["properties"].as_object() {
            values.extend(members.keys().cloned());
        }
    }
    values
}

/// The wire value that the package's own map gives a decision name.
fn wire_value<'a>(connector: &'a Value, name: &str) -> Option<&'a str> {
    connector["decision_response"]["decisions"]
        .as_array()?
        .iter()
        .find(|mapped| mapped["decision"].as_str() == Some(name))?["value"]
        .as_str()
}

/// The table's strong answers hold to the packages the repository ships and to the upstream's own
/// pinned schemas: every bundled package has exactly one entry, every entry is a package that can
/// be read here at the digest it names, and an answer is strong only where its wire value is the
/// single-request approval, with the plain refusal beside it.
#[test]
fn the_table_of_strong_answers_holds_each_bundled_package_to_its_pinned_schemas() {
    let root = root();
    let table = read_json(&root.join(TABLE));
    let entries = table["packages"]
        .as_array()
        .expect("the table lists packages");

    // (1) The bundled packages are the folders that stand there, and each one's digest is the one
    // the host computes.
    let bundled_root = root.join(BUNDLED);
    let bundled: Vec<(String, String)> = package_folders(&bundled_root)
        .iter()
        .map(|folder| {
            let label = folder
                .strip_prefix(&bundled_root)
                .expect("a package folder stands under its root")
                .display()
                .to_string();
            let digest = package_digest(&label, folder);
            (label, digest)
        })
        .collect();
    assert!(
        !bundled.is_empty(),
        "no bundled package stands under {BUNDLED}"
    );

    // (2) Every bundled package has exactly one entry.
    for (label, digest) in &bundled {
        let held = entries
            .iter()
            .filter(|entry| entry["digest"].as_str() == Some(digest.as_str()))
            .count();
        assert_eq!(
            held, 1,
            "{label}: the table holds {held} entries for the digest {digest}, and it must hold exactly one"
        );
    }

    // (3) Every entry is a package this repository holds, bundled or released, at the digest the
    // entry names.
    let mut folders_of_entries = Vec::new();
    for entry in entries {
        let key = entry["digest"].as_str().expect("an entry names a digest");
        let relative = format!(
            "{}/{}/{}",
            entry["publisher"]
                .as_str()
                .expect("an entry names a publisher"),
            entry["name"].as_str().expect("an entry names a name"),
            entry["version"].as_str().expect("an entry names a version"),
        );
        let held: Vec<PathBuf> = [BUNDLED, RELEASED]
            .iter()
            .map(|tree| root.join(tree).join(&relative))
            .filter(|folder| folder.join(MANIFEST_FILE).is_file())
            .collect();
        assert!(
            !held.is_empty(),
            "{relative}: the table names a package that neither {BUNDLED} nor {RELEASED} holds"
        );
        let matching = held
            .iter()
            .find(|folder| package_digest(&relative, folder) == key);
        assert!(
            matching.is_some(),
            "{relative}: no copy of the package has the digest {key} that the table names"
        );
        folders_of_entries.push((relative, matching.cloned().expect("a copy matches")));
    }

    // (4) Every pinned schema offers each value that this case lists for it, and the four lists of
    // a method stand apart.
    for upstream in UPSTREAMS {
        let offered = schema_values(&root.join(upstream.schema));
        let lists = [
            upstream.single_request,
            upstream.wider,
            upstream.plain_refusal,
            upstream.stopping_refusal,
        ];
        let mut seen = BTreeSet::new();
        for value in lists.iter().flat_map(|list| list.iter()) {
            assert!(
                offered.contains(*value),
                "{} {}: the schema {} does not offer {value}",
                upstream.package,
                upstream.method,
                upstream.schema
            );
            assert!(
                seen.insert(*value),
                "{} {}: {value} stands in two of this case's lists",
                upstream.package,
                upstream.method
            );
        }
    }

    // (4) For each method of an entry: the manifest offers both named decisions, and they differ;
    // the package's own map gives each a wire value; the allowing one is a single-request approval
    // and the refusing one a plain refusal, by the schema's own enumeration.
    // (5) Neither wire value is one that approves more or one that stops the turn.
    for ((relative, folder), entry) in folders_of_entries.iter().zip(entries) {
        let methods = entry["methods"]
            .as_object()
            .expect("an entry holds methods");
        if methods.is_empty() {
            continue;
        }
        let name = entry["name"].as_str().expect("an entry names a name");
        let manifest = read_json(&folder.join(MANIFEST_FILE));
        let connector = read_json(&folder.join("connector.json"));
        let offered = offered_names(&manifest);
        for (method, answers) in methods {
            let listed = UPSTREAMS
                .iter()
                .find(|upstream| upstream.package == name && upstream.method == method);
            assert!(
                listed.is_some(),
                "{relative} {method}: this case lists no pinned response schema and no reviewed request for this method, so the table cannot give it a strong answer"
            );
            let upstream = listed.expect("the method is listed");

            // The request: every member of its parameters is one that a person read.
            let request = read_json(&root.join(upstream.request_schema));
            let parameters = request["definitions"][upstream.request_parameters]["properties"]
                .as_object()
                .map(|members| members.keys().cloned().collect::<Vec<String>>())
                .unwrap_or_default();
            assert!(
                !parameters.is_empty(),
                "{relative} {method}: the pinned request schema {} holds no parameters named {}",
                upstream.request_schema,
                upstream.request_parameters
            );
            for member in &parameters {
                assert!(
                    upstream
                        .reviewed_members
                        .iter()
                        .any(|(reviewed, reason)| reviewed == member && !reason.trim().is_empty()),
                    "{relative} {method}: the request has the member {member}, which nobody has read for what it asks of the strong answer; add it to this case's reviewed members with the reason that it does not widen what accept grants, or take the method out of the table"
                );
            }
            let members = answers.as_object().expect("a method holds an object");
            assert_eq!(
                members.len(),
                2,
                "{relative} {method}: a method holds allow_once and refuse and nothing else"
            );
            let allow_once = answers["allow_once"]
                .as_str()
                .expect("a method names allow_once");
            let refuse = answers["refuse"].as_str().expect("a method names refuse");
            assert_ne!(
                allow_once, refuse,
                "{relative} {method}: allow_once and refuse name one decision"
            );
            assert!(
                offered.contains(allow_once) && offered.contains(refuse),
                "{relative} {method}: the manifest offers {offered:?}, and does not offer both {allow_once} and {refuse}"
            );
            let route = connector["routes"]
                .as_array()
                .expect("a connector lists its routes")
                .iter()
                .find(|route| route["wire_name"].as_str() == Some(method.as_str()))
                .unwrap_or_else(|| {
                    panic!("{relative} {method}: the connector has no route of this name")
                });
            let answered = connector["decision_response"]["answers"]
                .as_array()
                .is_some_and(|answers| answers.contains(&route["method"]));
            assert!(
                answered,
                "{relative} {method}: the connector's decision map does not answer this method"
            );
            let allow_wire = wire_value(&connector, allow_once).unwrap_or_else(|| {
                panic!("{relative} {method}: the package's map gives {allow_once} no wire value")
            });
            let refuse_wire = wire_value(&connector, refuse).unwrap_or_else(|| {
                panic!("{relative} {method}: the package's map gives {refuse} no wire value")
            });
            assert!(
                upstream.single_request.contains(&allow_wire),
                "{relative} {method}: allow_once is {allow_once}, whose wire value {allow_wire} is not a single-request approval of {}",
                upstream.schema
            );
            assert!(
                upstream.plain_refusal.contains(&refuse_wire),
                "{relative} {method}: refuse is {refuse}, whose wire value {refuse_wire} is not a plain refusal of {}",
                upstream.schema
            );
            for (kind, value) in [("allow_once", allow_wire), ("refuse", refuse_wire)] {
                assert!(
                    !upstream.wider.contains(&value),
                    "{relative} {method}: {kind} has the wire value {value}, which approves more than this request"
                );
                assert!(
                    !upstream.stopping_refusal.contains(&value),
                    "{relative} {method}: {kind} has the wire value {value}, which also stops the agent's turn"
                );
            }
        }
    }
}
