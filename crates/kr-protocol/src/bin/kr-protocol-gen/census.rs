//! The census: every difference between a release and a later commit, one keyed line each.
//!
//! ```text
//! kr-protocol-gen --census --base TAG --head COMMIT [--complete] [--content] [--strict-base]
//! ```
//!
//! The base is a release tag (`packages/v<version>+<commit>`) and the head is any commit. Eight
//! inputs are read as text from git at both commits, so the census needs no build of either and
//! writes nothing. Each one prints `== input <name> read <path> at <commit> and <commit> ...` and then
//! one line for each difference:
//!
//! ```text
//! <input> TAB <key> TAB <kind> TAB <digest>
//! ```
//!
//! The identity of a line is its four columns. The digest is the first twelve hex characters of the
//! SHA-256 of canonical JSON, which is the text `serde_json::Value::to_string` gives (members
//! sorted, no spaces), of `{"kind": <kind>, "before": <value or null>, "after": <value or null>}`;
//! for a line of the walker it is of `{"at": .., "detail": .., "kind": <kind>}`. A value is read
//! from the commit as it stands, and only the schema layers take the annotations out of it. A
//! difference is a new line, never a changed digest of an old one, so a decision about a value does
//! not carry over to the next value of the same key. The kinds are printed in `== kinds`, separated
//! by `, `.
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
//!   of the entries of its root `properties` are in no text line. For `Method` the digest is over
//!   the annotations that do not belong to a branch's description, by pointer, and the sorted pairs
//!   of method name and description of its branches, so that methods which change places print
//!   nothing.
//!
//! The other inputs have no layers. Each top-level member that is not a keyed list is a line, keyed
//! by its name. A keyed list prints one line for each row (`methods:<name>`) and none of its own;
//! a list of names prints one line for each name that one side lacks. The component interface prints
//! one line and then its unified diff as lines that begin `# `, which are no line of the census. The
//! plugin host names and the table of public majors are read from the source at each commit.
//!
//! The census exits 2 when an input is absent at either commit or cannot be read, when two lines
//! share an identity or a key cannot be printed unambiguously, when the base is no release tag or is
//! above the head's level, and when this checkout's release tags are not origin's (the census never
//! fetches). It then prints no line of any input. `--complete` also exits 2 for an input the census
//! does not read yet, and `--strict-base` for a base that is not the release the head names.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use kr_protocol::retained::{Difference, DifferenceKind};
use serde_json::{Map, Value, json};

use crate::in_level::{SCHEMA_PATH, SDK_SCHEMA_PATH};
use crate::public_contract::all_differences;
use crate::releases::{Release, agree_with_origin, file_at, git_in, inventory, release_of};

/// The inputs the census does not read.
const NOT_IMPLEMENTED: [&str; 9] = [
    "worker-table",
    "method-authority",
    "package-contract",
    "wit",
    "plugin-host",
    "public-majors",
    "lock",
    "limits",
    "command-line",
];

/// What the census does not see, in the words the output prints.
const NOT_SEEN: [&str; 4] = [
    "the title and the description of a schema's own root and of the entries of its properties",
    "the structure of the component interface beyond its text and its diff",
    "the frames that the plugin host protocols name",
    "the order of the rows of a keyed list",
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
}

impl CensusKind {
    const ALL: [Self; 15] = [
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
        }
    }
}

/// How a value that one side lacks or both have differently is named.
#[derive(Clone, Copy)]
enum Group {
    Definition,
    RootEntry,
}

/// The kind of the difference between `before` and `after`, when there is one.
fn change_kind(group: Group, before: Option<&Value>, after: Option<&Value>) -> Option<CensusKind> {
    let (added, removed, changed) = match group {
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
/* Inputs                                                                                       */
/* -------------------------------------------------------------------------------------------- */

/// The two commits of a census, and where to read them.
struct Commits<'a> {
    repository: &'a Path,
    base: &'a str,
    head: &'a str,
}

/// What reading one input gave.
struct ReadInput {
    /// What follows `== input <name> read ` in the output.
    detail: String,
    lines: Vec<CensusLine>,
    /// Lines that are no line of the census, printed after it.
    comments: Vec<String>,
}

enum InputState {
    NotImplemented,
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

impl Commits<'_> {
    /// The text of `path` at the base and at the head.
    fn both(&self, path: &str) -> Result<(String, String), String> {
        let at = |commit: &str, side: &str| -> Result<Option<String>, String> {
            file_at(self.repository, commit, path).map_err(|error| {
                format!(
                    "{path} cannot be read at the {side} {}: {error}",
                    short(commit)
                )
            })
        };
        let old = at(self.base, "base")?
            .ok_or_else(|| format!("{path} is absent at the base {}", short(self.base)))?;
        let new = at(self.head, "head")?
            .ok_or_else(|| format!("{path} is absent at the head {}", short(self.head)))?;
        Ok((old, new))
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
        })
    }

    /// Every input, in the order of the output.
    fn inputs(&self) -> Vec<InputReport> {
        let mut inputs = vec![
            report_of("protocol", self.schema("protocol", SCHEMA_PATH)),
            report_of("sdk", self.schema("sdk", SDK_SCHEMA_PATH)),
        ];
        inputs.extend(NOT_IMPLEMENTED.map(|name| InputReport {
            name,
            state: InputState::NotImplemented,
        }));
        inputs
    }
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
    let origin = agree_with_origin(repository, &releases, &head);
    let tags_of_the_level = releases
        .iter()
        .filter(|other| other.level() == release.level())
        .count();
    let inputs = Commits {
        repository,
        base: &release.commit,
        head: &head,
    }
    .inputs();
    Ok(Gathered {
        release,
        head,
        tags_of_the_level,
        origin,
        inputs,
    })
}

/// A census that could not start: the error, and the end.
fn refused(error: String) -> CensusReport {
    CensusReport {
        exit: 2,
        text: format!("== error {}\n== census end exit 2\n", first_line(&error)),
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
        Err(error) => refused(error),
    }
}

fn finish(options: &CensusOptions, gathered: Gathered) -> CensusReport {
    let Gathered {
        release,
        head,
        tags_of_the_level,
        origin,
        inputs,
    } = gathered;
    let _ = (options.complete, options.content, options.strict_base);
    let mut errors: Vec<String> = Vec::new();
    if let Err(error) = &origin {
        errors.push(error.clone());
    }
    let mut records: Vec<String> = Vec::new();
    for input in &inputs {
        match &input.state {
            InputState::Failed(error) => errors.push(error.clone()),
            InputState::NotImplemented => {}
            InputState::Read(read) => records.extend(read.lines.iter().map(CensusLine::render)),
        }
    }
    if let Err(error) = check_identities(&records) {
        errors.push(error);
    }
    let exit = if errors.is_empty() { 0 } else { 2 };
    let mut out: Vec<String> = Vec::new();
    {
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
        for input in &inputs {
            match &input.state {
                InputState::NotImplemented => {
                    out.push(format!("== input {} not implemented", input.name));
                }
                InputState::Failed(_) => out.push(format!("== input {} failed", input.name)),
                InputState::Read(read) => {
                    out.push(format!("== input {} read {}", input.name, read.detail));
                    if exit == 0 {
                        out.extend(read.lines.iter().map(CensusLine::render));
                        out.extend(read.comments.iter().cloned());
                    }
                }
            }
        }
        if exit == 0 {
            for input in &inputs {
                if let InputState::Read(read) = &input.state {
                    for kind in CensusKind::ALL {
                        let count = read.lines.iter().filter(|line| line.kind == kind).count();
                        if count > 0 {
                            out.push(format!("== count {} {} {count}", input.name, kind.word()));
                        }
                    }
                    out.push(format!(
                        "== count {} total {}",
                        input.name,
                        read.lines.len()
                    ));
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
