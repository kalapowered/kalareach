//! The census: every difference between a release and a later commit, one keyed line each.
//!
//! ```text
//! kr-protocol-gen --census --base TAG --head COMMIT [--complete] [--content] [--strict-base]
//!                  [--cli-base FILE --cli-head FILE]
//! kr-protocol-gen --lock-range BASE HEAD
//! ```
//!
//! The base is a release tag (`packages/v<version>+<commit>`) and the head is any commit. Twelve
//! inputs are read as text from git at both commits, and the reach of the stored formats also at
//! every release of the base's level, so the census needs no build of either and writes nothing.
//! Each one prints `== input <name> read <path> at <commit> and <commit> ...` and then one line for
//! each difference:
//!
//! ```text
//! <input> TAB <key> TAB <kind> TAB <digest>
//! ```
//!
//! The identity of a line is its four columns. The digest is the first twelve hex characters of the
//! SHA-256 of canonical JSON, which is the text `serde_json::Value::to_string` gives (members
//! sorted, no spaces), of `{"kind": <kind>, "before": <value or null>, "after": <value or null>}`;
//! for a line of the walker it is of `{"at": .., "detail": .., "kind": <kind>}`. A value is read
//! from the commit as it stands, and only the schema layers take the annotations out of it. In layer
//! N, in the text lines and in the tables a difference is a new line, never a changed digest of an
//! old one, so a decision about a value does not carry over to the next value of the same key; a
//! line of the walker holds no value, so a second change of one keyword at one place gives the same
//! line, and layer N tells the two apart. The kinds are printed in `== kinds`, separated by `, `.
//!
//! The two schemas (`protocol` and `sdk`) print three layers:
//!
//! * layer N compares by name, raw, without following a reference. Each definition and each entry of
//!   the root's `properties` that is new, gone or different is a line (`definition ..`,
//!   `root-entry ..`, keyed `<name>` and `$root.<name>`), and one line (`root-keywords changed`, key
//!   `$root`) holds every keyword of the root that is neither `$defs` nor `properties`. The values
//!   have their annotations taken out by the rule the surface comparison uses (`description` and
//!   `title` where the value is a text, whatever the keyword's place; a member of that name inside
//!   `properties`, `$defs`, `patternProperties` or `dependentSchemas` and the values of `default`,
//!   `const`, `enum` and `examples` stay). Layer N is the authority: its digest covers the values.
//! * layer W is the walker of the public contract with every definition a root. It lists what an
//!   earlier reader accepts too, an arrival among them, and writes one line for each keyword that
//!   differs at a place. A line is keyed `<at>|<detail>` and takes the kind `required` where the
//!   detail is `now required` or `no longer required`, and `walker added|removed|changed` for the
//!   rest. The walker sorts its lines and drops equal ones, and two lists of one place can share a
//!   label, so W does not show every change; it explains what layer N counts.
//! * text lines (`<definition>#text`, kind `text`) hold every annotation inside a definition, by its
//!   JSON pointer from the definition, and print for each definition whose annotations differ,
//!   a new or gone definition included, read against nothing. The schema's own annotations and those
//!   of the entries of its root `properties` are in no text line. The value of a side is a JSON
//!   object from the RFC 6901 pointer of each annotation (a `~` in a key is written `~0` and a `/`
//!   `~1`; the definition itself is the empty pointer) to its text, `null` where the definition is
//!   not there, and the digest is over `{"kind": "text", "before": .., "after": ..}` of the two
//!   sides. For `Method` the value is `{"annotations": {<pointer>: <text>, ..}, "methods":
//!   [[<method name>, <description or null>], ..]}`: the annotations are those that are not a
//!   branch's description, by pointer, and the pairs of its branches are sorted by name and then
//!   by description, `null` first, so that methods which change places print nothing.
//!
//! The other inputs have no layers. Each top-level member that is not a keyed list is a line, keyed
//! by its name. A keyed list prints one line for each row (`methods:<name>`) and none of its own;
//! a list of names prints one line for each name that one side lacks. The component interface prints
//! one line and then its unified diff as lines that begin `# `, which are no line of the census. The
//! plugin host names and the table of public majors are read from the source at each commit. The
//! limits are the wire crate's `pub const` items whose name starts with `MAX_`, ends with `_MAX` or
//! contains `LIMIT`, read from its source at each commit: a line is keyed by the constant's name, and
//! its value is the item's token text, never a number. A name that more than one item defines has
//! the text of each definition, in path order, so a change to any of them prints `changed`.
//!
//! The inputs `lock` and `reach` read `stored-formats.lock`: the module `lock` says how they print,
//! and what `--lock-range` prints.
//!
//! The command line is read from two crawl files that `scripts/cli-census.sh` made from `kr` at the
//! base and at the head, not from git. Its lines are keyed by the kind of the crawl's line and the
//! command path, and a line of a command, a flag or an argument is added, removed or changed (the
//! value name, the short form and the default are what a changed line holds). Each file's first
//! line has to name the commit it is for, and the two files have to agree on the platform, the
//! profile and the width and hold two binaries, or the census exits 2. The crawl keeps what help
//! shows of a command path, a flag, a value name and a default; the other forms of a command line
//! are named in the `not seen` lines. Without `--cli-base` and `--cli-head` the input prints
//! `not seen`, and `--complete` does not fail on it.
//!
//! The input `host-record` reads the recorded frames of the fourth plugin host protocol, which the
//! levels from 0.79 speak: the module `host_record` says how it prints. No release below that level
//! has the file. Where the base is below that level and lacks the file, the input prints one line of
//! kind `absent`, keyed by the path, and none of the head's lines, and the census does not fail: the
//! `== input` line then reads `read <path> at <commit> only (absent at the base)`. The head's file is
//! still read and held to the shape the lines need. Every other absent file fails the census as
//! before: one that the head lacks, one that a base at that level or above lacks, and one of an
//! input that has no first level.
//!
//! The census exits 2 when an input is absent at either commit (but for the file of an input that
//! begins at a later level than the base's, as above), does not parse as the kind of file it is, or
//! cannot be read; when a release of the base's level has no lock, or one that is not JSON or
//! has a version that is no number; when the head's record of the release below its level does not
//! parse; when two lines share an identity or a key cannot be printed unambiguously; when the base is
//! no release tag or is above the head's level; and when this checkout's release tags are not
//! origin's (the census never fetches). It then prints no line of any input. `--complete` also exits 2 for an
//! input the census does not read yet, and `--strict-base` for a base that is not the release the
//! head names.
//!
//! The `== base` line says whether the base is the release the head names. `agree yes` means that
//! the base is the release before the head and the head's record of that release names it, or, for
//! a base at the head's own level, that the releases kept for that level list it. That is a question
//! of which releases are kept and not of where they lie in history: a base at the head's own level
//! that lies after the head reads `agree yes` as well, and a release of the head's own commit is not
//! kept for the head, so it reads `agree no`. A flag that is given twice is refused.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use kr_protocol::retained::{Difference, DifferenceKind};
use kr_protocol::update::CompatibilityLevel;
use serde_json::{Map, Value, json};

use crate::command_line::{self, Crawl, Crawls};
use crate::in_level::{SCHEMA_PATH, SDK_CONTRACT_PATH, SDK_SCHEMA_PATH};
use crate::limits;
use crate::public_contract::all_differences;
use crate::releases::{
    Release, agree_with_origin, file_at, git_in, inventory, kept, package_version_at, release_of,
};
use crate::{predecessor, retained};

mod host_record;
mod lock;

pub use lock::lock_range;

const WORKER_PATH: &str = "crates/kr-protocol/worker-surface.json";
const AUTHORITY_PATH: &str = "packages/protocol/schema/method-authority.json";
const WIT_PATH: &str = "packages/plugin-sdk/wit/kalareach-plugin.wit";
const MAJORS_PATH: &str = "crates/kr-protocol/src/hello.rs";

/// The inputs the census does not read.
const NOT_IMPLEMENTED: [&str; 0] = [];

/// What the census does not see, in the words the output prints.
const NOT_SEEN: [&str; 20] = [
    "the title and the description of a schema's own root, inside its keywords and inside the entries of its properties",
    "the structure of the component interface beyond its text and its diff",
    "the frames that the plugin host protocols name",
    "more than numerical reach: the paths a target keeps, the way a store records its version and the policies of an organisation, which an update or a return also checks",
    "the order of the rows of a keyed list and of the names of a list of names",
    "a keyed list, a list of names or a root properties object that is absent on one side and empty on the other",
    "the layout of a JSON file: its white space, the order of its members, a member it repeats, the escapes of a string and the spelling of a number that reads as the same number",
    "a constant of the wire crate whose name no pattern of the limit rule matches (MAX_ first, _MAX last, LIMIT inside)",
    "a limit constant of another crate, of the wire crate's #[cfg(test)] code, or inside an impl block, a function or a macro",
    "a limit constant of the wire crate that is not plain pub, such as pub(crate) or private",
    "a pub limit constant of the wire crate with an attribute other than a doc comment",
    "the value of a limit constant that names another constant: it changes only with its own text",
    "the aliases of a command, which help shows and the crawl of the command line does not keep",
    "the possible values of a flag or an argument, which help shows and the crawl does not keep",
    "whether a flag is required, which only the usage line of a command's help shows",
    "the exit codes of a command",
    "the output that a command prints under --json",
    "what a command reads from standard input",
    "the hidden arguments of a command, which help does not show",
    "whether a recorded frame still reads and writes back in this build: the census compares the record's text",
];

/// What a census is asked to read and how.
pub struct CensusOptions {
    /// The release tag the census starts from, `packages/v<version>+<commit>`.
    pub base: String,
    /// The commit the census ends at.
    pub head: String,
    /// Also fail on an input the census does not read.
    pub complete: bool,
    /// Print the lines alone.
    pub content: bool,
    /// Also fail when the base is not the release the head's record names.
    pub strict_base: bool,
    /// The two crawls of the command line, when the census is given them.
    pub command_line: Option<Crawls>,
}

/// What a census printed and how it ended.
pub struct CensusReport {
    /// 0 when every input was read, 2 otherwise.
    pub exit: u8,
    /// Everything the census prints on its standard output.
    pub text: String,
    /// Why the census exited 2.
    pub errors: Vec<String>,
}

/// The kinds of line, in the order `== kinds` prints them.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CensusKind {
    Added,
    Removed,
    Changed,
    DefinitionAdded,
    DefinitionRemoved,
    DefinitionChanged,
    RootEntryAdded,
    RootEntryRemoved,
    RootEntryChanged,
    RootKeywordsChanged,
    WalkerAdded,
    WalkerRemoved,
    WalkerChanged,
    Required,
    Text,
    Member,
    Reach,
    Update,
    NotListed,
    Absent,
}

impl CensusKind {
    const ALL: [Self; 20] = [
        Self::Added,
        Self::Removed,
        Self::Changed,
        Self::DefinitionAdded,
        Self::DefinitionRemoved,
        Self::DefinitionChanged,
        Self::RootEntryAdded,
        Self::RootEntryRemoved,
        Self::RootEntryChanged,
        Self::RootKeywordsChanged,
        Self::WalkerAdded,
        Self::WalkerRemoved,
        Self::WalkerChanged,
        Self::Required,
        Self::Text,
        Self::Member,
        Self::Reach,
        Self::Update,
        Self::NotListed,
        Self::Absent,
    ];

    fn word(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Removed => "removed",
            Self::Changed => "changed",
            Self::DefinitionAdded => "definition added",
            Self::DefinitionRemoved => "definition removed",
            Self::DefinitionChanged => "definition changed",
            Self::RootEntryAdded => "root-entry added",
            Self::RootEntryRemoved => "root-entry removed",
            Self::RootEntryChanged => "root-entry changed",
            Self::RootKeywordsChanged => "root-keywords changed",
            Self::WalkerAdded => "walker added",
            Self::WalkerRemoved => "walker removed",
            Self::WalkerChanged => "walker changed",
            Self::Required => "required",
            Self::Text => "text",
            Self::Member => "member",
            Self::Reach => "reach",
            Self::Update => "update",
            Self::NotListed => "not listed",
            Self::Absent => "absent",
        }
    }
}

/// How a value that one side lacks or both have differently is named.
#[derive(Clone, Copy)]
enum Group {
    Plain,
    Definition,
    RootEntry,
}

/// The kind of the difference between `before` and `after`, when there is one.
fn change_kind(group: Group, before: Option<&Value>, after: Option<&Value>) -> Option<CensusKind> {
    let (added, removed, changed) = match group {
        Group::Plain => (CensusKind::Added, CensusKind::Removed, CensusKind::Changed),
        Group::Definition => (
            CensusKind::DefinitionAdded,
            CensusKind::DefinitionRemoved,
            CensusKind::DefinitionChanged,
        ),
        Group::RootEntry => (
            CensusKind::RootEntryAdded,
            CensusKind::RootEntryRemoved,
            CensusKind::RootEntryChanged,
        ),
    };
    match (before, after) {
        (None, Some(_)) => Some(added),
        (Some(_), None) => Some(removed),
        (Some(old), Some(new)) if old != new => Some(changed),
        _ => None,
    }
}

/// The first twelve hex characters of the SHA-256 of the canonical JSON of `value`.
fn digest12(value: &Value) -> String {
    kr_cbor::sha256(value.to_string().as_bytes())
        .iter()
        .take(6)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// One line of the census.
struct CensusLine {
    input: &'static str,
    key: String,
    kind: CensusKind,
    digest: String,
}

impl CensusLine {
    fn new(
        input: &'static str,
        key: String,
        kind: CensusKind,
        before: Option<&Value>,
        after: Option<&Value>,
    ) -> Self {
        let digest = digest12(&json!({ "kind": kind.word(), "before": before, "after": after }));
        Self {
            input,
            key,
            kind,
            digest,
        }
    }

    fn render(&self) -> String {
        format!(
            "{}\t{}\t{}\t{}",
            self.input,
            self.key,
            self.kind.word(),
            self.digest
        )
    }
}

/// Fails when two of `lines` are one identity, or a line cannot be read back as four columns.
///
/// # Errors
///
/// Says which line.
pub fn check_identities(lines: &[String]) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    for line in lines {
        if line.contains(['\n', '\r']) || line.split('\t').count() != 4 {
            return Err(format!(
                "a line whose key cannot be printed unambiguously: {line:?}"
            ));
        }
        if !seen.insert(line.as_str()) {
            return Err(format!("two lines have one identity: {line:?}"));
        }
    }
    Ok(())
}

/* -------------------------------------------------------------------------------------------- */
/* Schemas                                                                                      */
/* -------------------------------------------------------------------------------------------- */

/// The keywords whose value is a description of the schema and decides nothing.
const ANNOTATIONS: [&str; 2] = ["description", "title"];

/// The keywords whose value is literal data and not a schema.
const LITERAL: [&str; 4] = ["default", "const", "enum", "examples"];

/// The keywords whose value maps names to schemas, so that a name in it is not a keyword.
const NAMED: [&str; 4] = [
    "properties",
    "$defs",
    "patternProperties",
    "dependentSchemas",
];

/// `node` without its annotations, by the rule the surface comparison uses: only a `description` or
/// a `title` whose value is a text is one, the values of `default`, `const`, `enum` and `examples`
/// are kept whole, and in a keyword that maps names to schemas a name is not a keyword (`names`).
fn strip(node: &Value, names: bool) -> Value {
    match node {
        Value::Object(members) if names => Value::Object(
            members
                .iter()
                .map(|(key, value)| (key.clone(), strip(value, false)))
                .collect(),
        ),
        Value::Object(members) => Value::Object(
            members
                .iter()
                .filter(|(key, value)| !(ANNOTATIONS.contains(&key.as_str()) && value.is_string()))
                .map(|(key, value)| {
                    if LITERAL.contains(&key.as_str()) {
                        (key.clone(), value.clone())
                    } else {
                        (key.clone(), strip(value, NAMED.contains(&key.as_str())))
                    }
                })
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(|item| strip(item, false)).collect()),
        other => other.clone(),
    }
}

/// Every annotation inside `node` by its JSON pointer, walked as [`strip`] does.
fn annotations(node: &Value, names: bool, pointer: &str, found: &mut BTreeMap<String, String>) {
    let escaped = |key: &str| key.replace('~', "~0").replace('/', "~1");
    match node {
        Value::Object(members) if names => {
            for (key, value) in members {
                annotations(value, false, &format!("{pointer}/{}", escaped(key)), found);
            }
        }
        Value::Object(members) => {
            for (key, value) in members {
                let at = format!("{pointer}/{}", escaped(key));
                match value.as_str() {
                    Some(text) if ANNOTATIONS.contains(&key.as_str()) => {
                        found.insert(at, text.to_owned());
                    }
                    _ if LITERAL.contains(&key.as_str()) => {}
                    _ => annotations(value, NAMED.contains(&key.as_str()), &at, found),
                }
            }
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                annotations(item, false, &format!("{pointer}/{index}"), found);
            }
        }
        _ => {}
    }
}

/// The keywords of a schema's own root other than `$defs`, `properties` and the annotations.
fn own_keywords(schema: &Value) -> Value {
    let mut own = Map::new();
    for (keyword, member) in schema.as_object().into_iter().flatten() {
        if !matches!(keyword.as_str(), "$defs" | "properties") {
            own.insert(keyword.clone(), member.clone());
        }
    }
    strip(&Value::Object(own), false)
}

/// The definitions of `schema`, as they stand.
fn definitions_of(schema: &Value) -> Result<&Map<String, Value>, String> {
    schema
        .get("$defs")
        .and_then(Value::as_object)
        .ok_or_else(|| "the schema has no $defs".to_owned())
}

/// The entries of a schema's own root `properties`, as they stand.
fn root_entries_of(schema: &Value) -> Result<BTreeMap<&str, &Value>, String> {
    match schema.get("properties") {
        None => Ok(BTreeMap::new()),
        Some(Value::Object(members)) => Ok(members
            .iter()
            .map(|(name, entry)| (name.as_str(), entry))
            .collect()),
        Some(_) => Err("the root's properties are not an object of members".to_owned()),
    }
}

/// A line for each name that `old` and `new` have differently, over values with their annotations
/// taken out.
fn named_lines<'a>(
    input: &'static str,
    group: Group,
    prefix: &str,
    old: impl Iterator<Item = (&'a str, &'a Value)>,
    new: impl Iterator<Item = (&'a str, &'a Value)>,
) -> Vec<CensusLine> {
    let old: BTreeMap<&str, Value> = old
        .map(|(name, value)| (name, strip(value, false)))
        .collect();
    let new: BTreeMap<&str, Value> = new
        .map(|(name, value)| (name, strip(value, false)))
        .collect();
    let names: BTreeSet<&str> = old.keys().chain(new.keys()).copied().collect();
    let mut lines = Vec::new();
    for name in names {
        let (before, after) = (old.get(name), new.get(name));
        if let Some(kind) = change_kind(group, before, after) {
            lines.push(CensusLine::new(
                input,
                format!("{prefix}{name}"),
                kind,
                before,
                after,
            ));
        }
    }
    lines
}

/// The line of a difference the walker found.
fn walker_line(input: &'static str, difference: &Difference) -> CensusLine {
    let kind = if matches!(
        difference.detail.as_str(),
        "now required" | "no longer required"
    ) {
        CensusKind::Required
    } else {
        match difference.kind {
            DifferenceKind::Added => CensusKind::WalkerAdded,
            DifferenceKind::Removed => CensusKind::WalkerRemoved,
            DifferenceKind::Changed => CensusKind::WalkerChanged,
        }
    };
    let digest =
        digest12(&json!({ "at": difference.at, "detail": difference.detail, "kind": kind.word() }));
    CensusLine {
        input,
        key: format!("{}|{}", difference.at, difference.detail),
        kind,
        digest,
    }
}

/// What the annotations of the definition `name` hold, for the text line.
fn text_of(name: &str, definition: &Value) -> Value {
    if name == "Method"
        && let Some(text) = method_text(definition)
    {
        return text;
    }
    let mut found = BTreeMap::new();
    annotations(definition, false, "", &mut found);
    json!(found)
}

/// The text of the `Method` definition by method name: its branches' descriptions as pairs of the
/// text constant and the description, sorted, and the annotations that are not one of those, by
/// pointer. None where a branch has no text constant, which reads like any other definition.
fn method_text(definition: &Value) -> Option<Value> {
    let branches = definition.get("oneOf")?.as_array()?;
    let mut methods: Vec<(&str, Option<&str>)> = Vec::new();
    for branch in branches {
        let branch = branch.as_object()?;
        methods.push((
            branch.get("const")?.as_str()?,
            branch.get("description").and_then(Value::as_str),
        ));
    }
    methods.sort_unstable();
    let mut found = BTreeMap::new();
    annotations(definition, false, "", &mut found);
    for index in 0..branches.len() {
        found.remove(&format!("/oneOf/{index}/description"));
    }
    Some(json!({ "annotations": found, "methods": methods }))
}

fn text_lines(
    input: &'static str,
    old: &Map<String, Value>,
    new: &Map<String, Value>,
) -> Vec<CensusLine> {
    let names: BTreeSet<&str> = old.keys().chain(new.keys()).map(String::as_str).collect();
    let mut lines = Vec::new();
    for name in names {
        let before = old.get(name).map(|definition| text_of(name, definition));
        let after = new.get(name).map(|definition| text_of(name, definition));
        if before != after {
            lines.push(CensusLine::new(
                input,
                format!("{name}#text"),
                CensusKind::Text,
                before.as_ref(),
                after.as_ref(),
            ));
        }
    }
    lines
}

/// The three layers over the two commits' schemas.
fn schema_lines(input: &'static str, old: &Value, new: &Value) -> Result<Vec<CensusLine>, String> {
    let (old_definitions, new_definitions) = (definitions_of(old)?, definitions_of(new)?);
    let mut lines = named_lines(
        input,
        Group::Definition,
        "",
        old_definitions
            .iter()
            .map(|(name, value)| (name.as_str(), value)),
        new_definitions
            .iter()
            .map(|(name, value)| (name.as_str(), value)),
    );
    lines.extend(named_lines(
        input,
        Group::RootEntry,
        "$root.",
        root_entries_of(old)?.into_iter(),
        root_entries_of(new)?.into_iter(),
    ));
    let (old_root, new_root) = (own_keywords(old), own_keywords(new));
    if old_root != new_root {
        lines.push(CensusLine::new(
            input,
            "$root".to_owned(),
            CensusKind::RootKeywordsChanged,
            Some(&old_root),
            Some(&new_root),
        ));
    }
    for difference in all_differences(old, new)? {
        lines.push(walker_line(input, &difference));
    }
    lines.extend(text_lines(input, old_definitions, new_definitions));
    Ok(lines)
}

/* -------------------------------------------------------------------------------------------- */
/* Tables                                                                                       */
/* -------------------------------------------------------------------------------------------- */

/// How a table's members are compared: which are lists of rows with a name, which are lists of names.
struct Shape {
    keyed: &'static [(&'static str, &'static str)],
    names: &'static [&'static str],
}

const WORKER_SHAPE: Shape = Shape {
    keyed: &[("methods", "name"), ("events", "name")],
    names: &["surface_roots", "peer_roots"],
};

const AUTHORITY_SHAPE: Shape = Shape {
    keyed: &[("methods", "method")],
    names: &[],
};

const CONTRACT_SHAPE: Shape = Shape {
    keyed: &[],
    names: &[],
};

/// The rows of a keyed list by the text in their `field`; none where the member is not there.
fn rows_of<'a>(
    member: &str,
    value: Option<&'a Value>,
    field: &str,
) -> Result<BTreeMap<&'a str, &'a Value>, String> {
    let mut rows = BTreeMap::new();
    let Some(value) = value else {
        return Ok(rows);
    };
    let list = value
        .as_array()
        .ok_or_else(|| format!("{member} is not a list"))?;
    for row in list {
        let name = row
            .get(field)
            .and_then(Value::as_str)
            .ok_or_else(|| format!("a row of {member} has no {field} that is a text"))?;
        if rows.insert(name, row).is_some() {
            return Err(format!("{member} lists {name} twice"));
        }
    }
    Ok(rows)
}

/// The names of a list of texts; none where the member is not there.
fn names_of<'a>(member: &str, value: Option<&'a Value>) -> Result<BTreeSet<&'a str>, String> {
    let mut names = BTreeSet::new();
    let Some(value) = value else {
        return Ok(names);
    };
    let list = value
        .as_array()
        .ok_or_else(|| format!("{member} is not a list"))?;
    for item in list {
        let name = item
            .as_str()
            .ok_or_else(|| format!("{member} holds something that is not a text"))?;
        if !names.insert(name) {
            return Err(format!("{member} lists {name} twice"));
        }
    }
    Ok(names)
}

/// A line for each member, row or name that `old` and `new` have differently, as `shape` says.
fn table_lines(
    input: &'static str,
    old: &Value,
    new: &Value,
    shape: &Shape,
) -> Result<Vec<CensusLine>, String> {
    let (Some(old), Some(new)) = (old.as_object(), new.as_object()) else {
        return Err("the document is not an object of members".to_owned());
    };
    let members: BTreeSet<&str> = old.keys().chain(new.keys()).map(String::as_str).collect();
    let mut lines = Vec::new();
    for member in members {
        let (before, after) = (old.get(member), new.get(member));
        if let Some((_, field)) = shape.keyed.iter().find(|(name, _)| *name == member) {
            let (old_rows, new_rows) = (
                rows_of(member, before, field)?,
                rows_of(member, after, field)?,
            );
            let names: BTreeSet<&str> = old_rows.keys().chain(new_rows.keys()).copied().collect();
            for name in names {
                let (old_row, new_row) = (old_rows.get(name).copied(), new_rows.get(name).copied());
                if let Some(kind) = change_kind(Group::Plain, old_row, new_row) {
                    lines.push(CensusLine::new(
                        input,
                        format!("{member}:{name}"),
                        kind,
                        old_row,
                        new_row,
                    ));
                }
            }
        } else if shape.names.contains(&member) {
            let (old_names, new_names) = (names_of(member, before)?, names_of(member, after)?);
            for name in old_names.symmetric_difference(&new_names) {
                let (kind, before, after) = if old_names.contains(name) {
                    (CensusKind::Removed, Some(Value::from(*name)), None)
                } else {
                    (CensusKind::Added, None, Some(Value::from(*name)))
                };
                lines.push(CensusLine::new(
                    input,
                    format!("{member}:{name}"),
                    kind,
                    before.as_ref(),
                    after.as_ref(),
                ));
            }
        } else if let Some(kind) = change_kind(Group::Plain, before, after) {
            lines.push(CensusLine::new(
                input,
                member.to_owned(),
                kind,
                before,
                after,
            ));
        }
    }
    Ok(lines)
}

/// A line for each name that one side's plugin host lacks.
fn host_lines(old: &[String], new: &[String]) -> Vec<CensusLine> {
    let (old, new): (BTreeSet<&String>, BTreeSet<&String>) =
        (old.iter().collect(), new.iter().collect());
    old.symmetric_difference(&new)
        .map(|name| {
            let value = Value::from(name.as_str());
            let (kind, before, after) = if old.contains(*name) {
                (CensusKind::Removed, Some(&value), None)
            } else {
                (CensusKind::Added, None, Some(&value))
            };
            CensusLine::new("plugin-host", (*name).clone(), kind, before, after)
        })
        .collect()
}

/// The rows of a record of public majors, by the key each is printed with: `major:<number>` for a
/// row, `digest` for the digest of the table's source.
fn record_rows(record: &str) -> Result<BTreeMap<String, String>, String> {
    let mut rows = BTreeMap::new();
    for line in record.lines() {
        let key = if let Some(rest) = line.strip_prefix("major=") {
            format!("major:{}", rest.split(' ').next().unwrap_or_default())
        } else if line.starts_with("digest=") {
            "digest".to_owned()
        } else {
            return Err(format!("a line that is no major and no digest: {line}"));
        };
        if rows.insert(key.clone(), line.to_owned()).is_some() {
            return Err(format!("{key} is in the record twice"));
        }
    }
    Ok(rows)
}

fn majors_lines(old: &str, new: &str) -> Result<Vec<CensusLine>, String> {
    let (old, new) = (record_rows(old)?, record_rows(new)?);
    let keys: BTreeSet<&String> = old.keys().chain(new.keys()).collect();
    let mut lines = Vec::new();
    for key in keys {
        let before = old.get(key).map(|row| Value::from(row.as_str()));
        let after = new.get(key).map(|row| Value::from(row.as_str()));
        if let Some(kind) = change_kind(Group::Plain, before.as_ref(), after.as_ref()) {
            lines.push(CensusLine::new(
                "public-majors",
                key.clone(),
                kind,
                before.as_ref(),
                after.as_ref(),
            ));
        }
    }
    Ok(lines)
}

/// A line for each limit constant that one side's wire crate lacks or has with other token text. The
/// value of a name is the text of each of its definitions, one on each line.
fn limit_lines(
    old: &BTreeMap<String, Vec<String>>,
    new: &BTreeMap<String, Vec<String>>,
) -> Vec<CensusLine> {
    let names: BTreeSet<&String> = old.keys().chain(new.keys()).collect();
    let mut lines = Vec::new();
    for name in names {
        let before = old.get(name).map(|texts| Value::from(texts.join("\n")));
        let after = new.get(name).map(|texts| Value::from(texts.join("\n")));
        if let Some(kind) = change_kind(Group::Plain, before.as_ref(), after.as_ref()) {
            lines.push(CensusLine::new(
                "limits",
                name.clone(),
                kind,
                before.as_ref(),
                after.as_ref(),
            ));
        }
    }
    lines
}

/* -------------------------------------------------------------------------------------------- */
/* Inputs                                                                                       */
/* -------------------------------------------------------------------------------------------- */

/// The two commits of a census, and where to read them.
struct Commits<'a> {
    repository: &'a Path,
    base: &'a str,
    head: &'a str,
    /// The releases of the base's level, which the reach reads.
    releases: &'a [Release],
    command_line: Option<&'a Crawls>,
}

/// What reading one input gave.
struct ReadInput {
    /// What follows `== input <name> read ` in the output.
    detail: String,
    lines: Vec<CensusLine>,
    /// Lines that are no line of the census, printed after it.
    comments: Vec<String>,
    /// Lines that head the input's lines, printed before them.
    headers: Vec<String>,
}

enum InputState {
    NotImplemented,
    /// An input that is read only where the census is given its files.
    NotSeen,
    Read(ReadInput),
    Failed(String),
}

struct InputReport {
    name: &'static str,
    state: InputState,
}

fn short(commit: &str) -> &str {
    commit.get(..12).unwrap_or(commit)
}

fn report_of(name: &'static str, read: Result<ReadInput, String>) -> InputReport {
    InputReport {
        name,
        state: match read {
            Ok(read) => InputState::Read(read),
            Err(error) => InputState::Failed(format!("{name}: {error}")),
        },
    }
}

/// What an input reads of a file that a release below the input's first level may lack.
enum Sides {
    /// The file at the base and at the head.
    Both(String, String),
    /// The file at the head alone: the base has none and its level is below the first one.
    HeadOnly(String),
}

impl Commits<'_> {
    /// The text of `path` at `commit`, which is the `side` of the census; none where it is absent.
    fn text_at(&self, path: &str, commit: &str, side: &str) -> Result<Option<String>, String> {
        file_at(self.repository, commit, path).map_err(|error| {
            format!(
                "{path} cannot be read at the {side} {}: {error}",
                short(commit)
            )
        })
    }

    /// The text of `path` at the head, which has to be there.
    fn at_head(&self, path: &str) -> Result<String, String> {
        self.text_at(path, self.head, "head")?
            .ok_or_else(|| format!("{path} is absent at the head {}", short(self.head)))
    }

    /// The text of `path` at the base and at the head.
    fn both(&self, path: &str) -> Result<(String, String), String> {
        let old = self
            .text_at(path, self.base, "base")?
            .ok_or_else(|| format!("{path} is absent at the base {}", short(self.base)))?;
        Ok((old, self.at_head(path)?))
    }

    /// The text of `path` for an input marked `historical-from <first>`: a base whose level is
    /// below `first` need not have the file, and every other base has to.
    fn both_from(
        &self,
        path: &str,
        first: CompatibilityLevel,
        base_level: CompatibilityLevel,
    ) -> Result<Sides, String> {
        match self.text_at(path, self.base, "base")? {
            Some(old) => Ok(Sides::Both(old, self.at_head(path)?)),
            None if base_level < first => Ok(Sides::HeadOnly(self.at_head(path)?)),
            None => Err(format!("{path} is absent at the base {}", short(self.base))),
        }
    }

    /// What an input prints for a file that only the head has: one line of kind `absent` and none
    /// of the file's own.
    fn head_only(&self, input: &'static str, path: &str) -> ReadInput {
        let (before, after) = (json!({ "present": false }), json!({ "present": true }));
        ReadInput {
            detail: format!("{path} at {} only (absent at the base)", short(self.head)),
            lines: vec![CensusLine::new(
                input,
                path.to_owned(),
                CensusKind::Absent,
                Some(&before),
                Some(&after),
            )],
            comments: Vec::new(),
            headers: Vec::new(),
        }
    }

    fn detail(&self, path: &str, old: &str, new: &str) -> String {
        format!(
            "{path} at {} and {} ({} and {} bytes)",
            short(self.base),
            short(self.head),
            old.len(),
            new.len()
        )
    }

    /// The JSON of `path` at the base and at the head, with the detail of the read.
    fn json_pair(&self, path: &str) -> Result<(Value, Value, String), String> {
        let (old, new) = self.both(path)?;
        let parse = |text: &str, side: &str| {
            serde_json::from_str::<Value>(text)
                .map_err(|error| format!("{path} at the {side} is not JSON: {error}"))
        };
        Ok((
            parse(&old, "base")?,
            parse(&new, "head")?,
            self.detail(path, &old, &new),
        ))
    }

    fn schema(&self, input: &'static str, path: &str) -> Result<ReadInput, String> {
        let (old, new, detail) = self.json_pair(path)?;
        Ok(ReadInput {
            detail,
            lines: schema_lines(input, &old, &new)?,
            comments: Vec::new(),
            headers: Vec::new(),
        })
    }

    fn table(&self, input: &'static str, path: &str, shape: &Shape) -> Result<ReadInput, String> {
        let (old, new, detail) = self.json_pair(path)?;
        Ok(ReadInput {
            detail,
            lines: table_lines(input, &old, &new, shape)?,
            comments: Vec::new(),
            headers: Vec::new(),
        })
    }

    fn wit(&self) -> Result<ReadInput, String> {
        let (old, new) = self.both(WIT_PATH)?;
        let detail = self.detail(WIT_PATH, &old, &new);
        if old == new {
            return Ok(ReadInput {
                detail,
                lines: Vec::new(),
                comments: Vec::new(),
                headers: Vec::new(),
            });
        }
        let line = CensusLine::new(
            "wit",
            "kalareach-plugin.wit".to_owned(),
            CensusKind::Changed,
            Some(&Value::from(old)),
            Some(&Value::from(new)),
        );
        let diff = git_in(
            self.repository,
            &[
                "diff",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                "-U3",
                self.base,
                self.head,
                "--",
                WIT_PATH,
            ],
        )?;
        Ok(ReadInput {
            detail,
            lines: vec![line],
            comments: diff.lines().map(|line| format!("# {line}")).collect(),
            headers: Vec::new(),
        })
    }

    fn plugin_host(&self) -> Result<ReadInput, String> {
        let old = retained::plugin_host_in(self.repository, self.base)?;
        let new = retained::plugin_host_in(self.repository, self.head)?;
        Ok(ReadInput {
            detail: format!(
                "the plugin host names at {} and {} ({} and {} names)",
                short(self.base),
                short(self.head),
                old.len(),
                new.len()
            ),
            lines: host_lines(&old, &new),
            comments: Vec::new(),
            headers: Vec::new(),
        })
    }

    fn public_majors(&self) -> Result<ReadInput, String> {
        let old = retained::expected_public_majors_in(self.repository, self.base)?;
        let new = retained::expected_public_majors_in(self.repository, self.head)?;
        Ok(ReadInput {
            detail: format!(
                "the table of public majors in {MAJORS_PATH} at {} and {} ({} and {} bytes of record)",
                short(self.base),
                short(self.head),
                old.len(),
                new.len()
            ),
            lines: majors_lines(&old, &new)?,
            comments: Vec::new(),
            headers: Vec::new(),
        })
    }

    /// The crawl of `side` read from `path`, which has to name `commit`.
    fn crawl(path: &Path, side: &str, commit: &str) -> Result<Crawl, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|error| format!("the {side} crawl cannot be read: {error}"))?;
        let crawl =
            command_line::parse(&text).map_err(|error| format!("the {side} crawl: {error}"))?;
        if crawl.header.commit != commit {
            return Err(format!(
                "the {side} crawl names commit {} and not the {side} {}",
                short(&crawl.header.commit),
                short(commit)
            ));
        }
        Ok(crawl)
    }

    fn command_line(&self, crawls: &Crawls) -> Result<ReadInput, String> {
        let old = Self::crawl(&crawls.base, "base", self.base)?;
        let new = Self::crawl(&crawls.head, "head", self.head)?;
        command_line::comparable(&old, &new)
            .map_err(|error| format!("the crawls cannot be compared: {error}"))?;
        let lines = command_line::differences(&old, &new)
            .into_iter()
            .map(|difference| {
                let kind = match (difference.before, difference.after) {
                    (None, _) => CensusKind::Added,
                    (_, None) => CensusKind::Removed,
                    _ => CensusKind::Changed,
                };
                let (before, after) = (
                    difference.before.map(Value::from),
                    difference.after.map(Value::from),
                );
                CensusLine::new(
                    "command-line",
                    difference.key.to_owned(),
                    kind,
                    before.as_ref(),
                    after.as_ref(),
                )
            })
            .collect();
        Ok(ReadInput {
            detail: format!(
                "the crawls of kr at {} and {} ({} and {} lines; platforms {} and {}; profiles {} and {})",
                short(self.base),
                short(self.head),
                old.rows.len(),
                new.rows.len(),
                old.header.platform,
                new.header.platform,
                old.header.profile,
                new.header.profile
            ),
            lines,
            comments: Vec::new(),
            headers: Vec::new(),
        })
    }

    fn limits(&self) -> Result<ReadInput, String> {
        let old = limits::limits_at(self.repository, self.base)?;
        let new = limits::limits_at(self.repository, self.head)?;
        Ok(ReadInput {
            detail: format!(
                "the limit constants of {} at {} and {} ({} and {} names)",
                limits::SOURCE_DIR,
                short(self.base),
                short(self.head),
                old.len(),
                new.len()
            ),
            lines: limit_lines(&old, &new),
            comments: Vec::new(),
            headers: Vec::new(),
        })
    }

    /// Every input, in the order of the output; `base_level` is the base's level.
    fn inputs(&self, base_level: CompatibilityLevel) -> Vec<InputReport> {
        let mut inputs = vec![
            report_of("protocol", self.schema("protocol", SCHEMA_PATH)),
            report_of(
                "worker-table",
                self.table("worker-table", WORKER_PATH, &WORKER_SHAPE),
            ),
            report_of(
                "method-authority",
                self.table("method-authority", AUTHORITY_PATH, &AUTHORITY_SHAPE),
            ),
            report_of("sdk", self.schema("sdk", SDK_SCHEMA_PATH)),
            report_of(
                "package-contract",
                self.table("package-contract", SDK_CONTRACT_PATH, &CONTRACT_SHAPE),
            ),
            report_of("wit", self.wit()),
            report_of("plugin-host", self.plugin_host()),
            report_of("public-majors", self.public_majors()),
            report_of("lock", self.lock()),
            report_of("reach", self.reach()),
            report_of("limits", self.limits()),
            report_of("host-record", self.host_record(base_level)),
        ];
        inputs.extend(NOT_IMPLEMENTED.map(|name| InputReport {
            name,
            state: InputState::NotImplemented,
        }));
        inputs.push(match self.command_line {
            Some(crawls) => report_of("command-line", self.command_line(crawls)),
            None => InputReport {
                name: "command-line",
                state: InputState::NotSeen,
            },
        });
        inputs
    }
}

/* -------------------------------------------------------------------------------------------- */
/* The base                                                                                     */
/* -------------------------------------------------------------------------------------------- */

/// What the head's record of the release below its level says.
struct ReleaseRecord {
    release: String,
    commit: String,
}

/// The `release` and `commit` lines of a record, which has `key=value` lines.
fn parse_record(text: &str, path: &str) -> Result<ReleaseRecord, String> {
    let mut found: BTreeMap<&str, &str> = BTreeMap::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| format!("{path} has a line that is no key=value: {line}"))?;
        if found.insert(key, value).is_some() {
            return Err(format!("{path} holds {key} twice"));
        }
    }
    let take = |key: &str| {
        found
            .get(key)
            .map(|value| (*value).to_owned())
            .ok_or_else(|| format!("{path} has no {key}"))
    };
    Ok(ReleaseRecord {
        release: take("release")?,
        commit: take("commit")?,
    })
}

/// What the census says of its base.
struct BaseCheck {
    /// The `== base` line and a `== base-check` line for each disagreement.
    lines: Vec<String>,
    agree: bool,
}

fn agree_word(agree: bool) -> &'static str {
    if agree { "yes" } else { "no" }
}

/// Compares the base with the release the head's history and its record name for the level below,
/// or, for a base at the head's own level, with the releases kept for that level.
fn base_check(
    repository: &Path,
    release: &Release,
    head: &str,
    head_level: CompatibilityLevel,
    releases: &[Release],
) -> Result<BaseCheck, String> {
    let mut notes: Vec<String> = Vec::new();
    let (before, record_text) = if release.level() == head_level {
        let listed = kept(releases, head_level, head)
            .iter()
            .any(|kept| kept.tag == release.tag);
        if !listed {
            notes.push(format!(
                "{} is not a release kept for the head's level",
                release.tag
            ));
        }
        ("not-applied".to_owned(), "not-applied".to_owned())
    } else {
        // `before` lists at least one release, or says why it cannot.
        let before = match predecessor::before(repository, head) {
            Ok(mut releases) => releases.pop().expect("a list of releases that has one"),
            Err(reason) => {
                notes.push(format!(
                    "the release before the head cannot be named: {}",
                    first_line(&reason)
                ));
                return Ok(BaseCheck {
                    lines: base_lines(release, "none", "none", notes),
                    agree: false,
                });
            }
        };
        if before.tag != release.tag {
            notes.push(format!(
                "the release before the head is {}, not the base",
                before.tag
            ));
        }
        let path = format!("crates/kr-protocol/retained/{}/RELEASE", before.level());
        let record_text = match file_at(repository, head, &path)
            .map_err(|error| format!("{path} at {head} cannot be read: {error}"))?
        {
            Some(text) => {
                let record = parse_record(&text, &path)?;
                if record.commit != release.commit {
                    notes.push(format!(
                        "the head's release record names commit {}, not the base's {}",
                        record.commit, release.commit
                    ));
                }
                let named = release
                    .tag
                    .strip_prefix("packages/v")
                    .unwrap_or(&release.tag);
                if record.release != named {
                    notes.push(format!(
                        "the head's release record names release {}, not {named}",
                        record.release
                    ));
                }
                record.release
            }
            None => {
                notes.push(format!("the head has no release record at {path}"));
                "none".to_owned()
            }
        };
        (before.tag, record_text)
    };
    let agree = notes.is_empty();
    Ok(BaseCheck {
        lines: base_lines(release, &before, &record_text, notes),
        agree,
    })
}

fn base_lines(release: &Release, before: &str, record: &str, notes: Vec<String>) -> Vec<String> {
    let agree = notes.is_empty();
    let mut lines = vec![format!(
        "== base {} {} predecessor {before} retained-release {record} agree {}",
        release.tag,
        release.commit,
        agree_word(agree)
    )];
    lines.extend(
        notes
            .into_iter()
            .map(|note| format!("== base-check {note}")),
    );
    lines
}

/* -------------------------------------------------------------------------------------------- */
/* The census                                                                                   */
/* -------------------------------------------------------------------------------------------- */

/// What a census read, before it decides how it ended.
struct Gathered {
    release: Release,
    head: String,
    tags_of_the_level: usize,
    origin: Result<(), String>,
    base: BaseCheck,
    inputs: Vec<InputReport>,
}

/// The full commit `head` names.
fn resolve(repository: &Path, head: &str) -> Result<String, String> {
    if head.starts_with('-') {
        return Err(format!("{head} is not a commit"));
    }
    git_in(
        repository,
        &["rev-parse", "--verify", &format!("{head}^{{commit}}")],
    )
    .map(|commit| commit.trim().to_owned())
}

fn gather(repository: &Path, options: &CensusOptions) -> Result<Gathered, String> {
    let release = release_of(repository, &options.base)?;
    let head = resolve(repository, &options.head)?;
    let releases = inventory(repository)?;
    let head_level = CompatibilityLevel::of(package_version_at(repository, &head)?);
    if release.level() > head_level {
        return Err(format!(
            "the base {} is at level {}, above the head's level {head_level}",
            release.tag,
            release.level()
        ));
    }
    let origin = agree_with_origin(repository, &releases, &head);
    let tags_of_the_level = releases
        .iter()
        .filter(|other| other.level() == release.level())
        .count();
    let base = base_check(repository, &release, &head, head_level, &releases)?;
    let level_releases = kept(&releases, release.level(), &head);
    let inputs = Commits {
        repository,
        base: &release.commit,
        head: &head,
        releases: &level_releases,
        command_line: options.command_line.as_ref(),
    }
    .inputs(release.level());
    Ok(Gathered {
        release,
        head,
        tags_of_the_level,
        origin,
        base,
        inputs,
    })
}

/// A census that could not start: the error, and the end.
fn refused(options: &CensusOptions, error: String) -> CensusReport {
    let text = if options.content {
        String::new()
    } else {
        format!("== error {}\n== census end exit 2\n", first_line(&error))
    };
    CensusReport {
        exit: 2,
        text,
        errors: vec![error],
    }
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or(text)
}

/// The census of `options` over the repository at `repository`.
pub fn census(repository: &Path, options: &CensusOptions) -> CensusReport {
    match gather(repository, options) {
        Ok(gathered) => finish(options, gathered),
        Err(error) => refused(options, error),
    }
}

/// The `== count` lines of an input: one for each kind of line it has, and the total.
fn count_lines(name: &str, lines: &[CensusLine]) -> Vec<String> {
    let mut counts = Vec::new();
    for kind in CensusKind::ALL {
        let count = lines.iter().filter(|line| line.kind == kind).count();
        if count > 0 {
            counts.push(format!("== count {name} {} {count}", kind.word()));
        }
    }
    counts.push(format!("== count {name} total {}", lines.len()));
    counts
}

fn finish(options: &CensusOptions, gathered: Gathered) -> CensusReport {
    let Gathered {
        release,
        head,
        tags_of_the_level,
        origin,
        base,
        inputs,
    } = gathered;
    let mut errors: Vec<String> = Vec::new();
    if let Err(error) = &origin {
        errors.push(error.clone());
    }
    let mut records: Vec<String> = Vec::new();
    for input in &inputs {
        match &input.state {
            InputState::Failed(error) => errors.push(error.clone()),
            InputState::NotImplemented if options.complete => errors.push(format!(
                "{}: the census does not read this input",
                input.name
            )),
            InputState::NotImplemented | InputState::NotSeen => {}
            InputState::Read(read) => records.extend(read.lines.iter().map(CensusLine::render)),
        }
    }
    if let Err(error) = check_identities(&records) {
        errors.push(error);
    }
    if options.strict_base && !base.agree {
        errors.push(format!(
            "the base {} is not the release the head names",
            release.tag
        ));
    }
    let exit = if errors.is_empty() { 0 } else { 2 };
    let mut out: Vec<String> = Vec::new();
    if options.content {
        if exit == 0 {
            out.extend(records);
        }
    } else {
        out.push(format!(
            "== census base {} {} head {head} tags-of-base-level {tags_of_the_level} origin-agrees {}",
            release.tag,
            release.commit,
            if origin.is_ok() { "yes" } else { "no" }
        ));
        out.push(format!(
            "== kinds {}",
            CensusKind::ALL.map(CensusKind::word).join(", ")
        ));
        out.extend(base.lines);
        for input in &inputs {
            match &input.state {
                InputState::NotImplemented => {
                    out.push(format!("== input {} not implemented", input.name));
                }
                InputState::NotSeen => out.push(format!("== input {} not seen", input.name)),
                InputState::Failed(_) => out.push(format!("== input {} failed", input.name)),
                InputState::Read(read) => {
                    out.push(format!("== input {} read {}", input.name, read.detail));
                    if exit == 0 {
                        out.extend(read.headers.iter().cloned());
                        out.extend(read.lines.iter().map(CensusLine::render));
                        out.extend(read.comments.iter().cloned());
                    }
                }
            }
        }
        if exit == 0 {
            for input in &inputs {
                if let InputState::Read(read) = &input.state {
                    out.extend(count_lines(input.name, &read.lines));
                }
            }
            out.extend(NOT_SEEN.map(|kind| format!("== not seen {kind}")));
        }
        out.extend(
            errors
                .iter()
                .map(|error| format!("== error {}", first_line(error))),
        );
        out.push(format!("== census end exit {exit}"));
    }
    let mut text = out.join("\n");
    if !text.is_empty() {
        text.push('\n');
    }
    CensusReport { exit, text, errors }
}
