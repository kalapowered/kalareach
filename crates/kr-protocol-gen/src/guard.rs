//! The guard after a level's first release: a commit is compared with every release of its level.
//!
//! ```text
//! kr-protocol-gen --guard --head COMMIT
//! ```
//!
//! For each release that the commit's level keeps (`kept`, which leaves out a release at the commit
//! itself) the guard runs the census from that release to the commit, without the crawl of the
//! command line, and reads every line of it. A line passes only when one of ten classes of change
//! admits it, and a `definition changed` line only when the two raw definitions are equal once what
//! the admitted classes allow has been taken out of the commit's. Every other line fails. The guard
//! reads git and writes nothing.
//!
//! ```text
//! fail <class> <census line>     one for each refusal; the class is the number of the class whose
//!                                rule the line breaks, or `none` where no class covers the line
//! note <text>                    what the guard cannot decide and a person has to
//! == guard <passed|refused> releases <n> runs <m>
//! ```
//!
//! The classes: 1 a new definition; 2 a new method; 3 an optional member of a read-only metadata
//! object; 4 a `reads_through` raise; 5 a new store at version 1; 6 a new section of the
//! configuration document; 7 an arrival of the plugin SDK; 8 a new `named` entry; 9 a new limit; 10
//! an added plugin host name. A line of kind `text` says nothing that a reader accepts and passes.
//!
//! It exits 0 when every line passed, 1 when a line failed and 2 when an input could not be read
//! (the census's own causes) or the commit is not this build's. A commit with no other release at its
//! level prints a note and exits 0.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{Map, Value};

use crate::census::{AUTHORITY_PATH, CensusOptions, MAJORS_PATH, WIT_PATH, census, strip};
use crate::in_level::{
    Head, LOCK_PATH, SCHEMA_PATH, SDK_CONTRACT_PATH, SDK_SCHEMA_PATH, WORKER_SURFACE_PATH, compare,
    configuration_level_at,
};
use crate::limits;
use crate::public_contract::PassedMember;
use crate::releases::{
    Release, agree_with_origin, file_at, git_in, inventory, kept, package_version_at,
};

/// The annotation of a definition that says its objects are read-only metadata.
const READ_ONLY_METADATA: &str = "x-kalareach-read-only-metadata";

/// The definition that lists the sections of the host configuration document.
const CONFIGURATION_DOCUMENT: &str = "ConfigurationDocument";

/// The store whose document has levels.
const CONFIGURATION_STORE: &str = "configuration";

/// What the guard printed and how it ended.
pub struct GuardReport {
    /// 0 when every line passed, 1 when a line failed, 2 when an input could not be read.
    pub exit: u8,
    /// Everything the guard prints on its standard output.
    pub text: String,
    /// Why the guard exited 2.
    pub errors: Vec<String>,
}

/// The guard for the commit `head` names, with this build as the commit's own.
pub fn at_commit(repository: &Path, head: &str) -> GuardReport {
    let built = git_in(
        repository,
        &["rev-parse", "--verify", &format!("{head}^{{commit}}")],
    )
    .and_then(|commit| Head::of_this_build(repository, commit.trim()));
    match built {
        Ok(head) => run(repository, &head),
        Err(error) => unread(error),
    }
}

/// The guard for `head`.
pub fn run(repository: &Path, head: &Head) -> GuardReport {
    match guard(repository, head) {
        Ok(report) => report,
        Err(error) => unread(error),
    }
}

fn unread(error: String) -> GuardReport {
    GuardReport {
        exit: 2,
        text: format!("== error {}\n", first_line(&error)),
        errors: vec![error],
    }
}

fn guard(repository: &Path, head: &Head) -> Result<GuardReport, String> {
    let inventory = inventory(repository)?;
    let releases = kept(&inventory, head.level, &head.commit);
    against(repository, head, &inventory, &releases)
}

/// The files and the folder that the census reads of a release. Two releases that hold the same
/// object at every one of them give the same census against one commit.
const INPUTS: [&str; 12] = [
    SCHEMA_PATH,
    SDK_SCHEMA_PATH,
    SDK_CONTRACT_PATH,
    WORKER_SURFACE_PATH,
    AUTHORITY_PATH,
    WIT_PATH,
    MAJORS_PATH,
    LOCK_PATH,
    "crates/kr-protocol/src/retained.rs",
    "crates/kr-plugin-service/src/protocol.rs",
    "packages/protocol/package.json",
    limits::SOURCE_DIR,
];

/// The first line of an error, which is the one a refusal prints.
fn first_line(error: &str) -> &str {
    error.lines().next().unwrap_or(error)
}

/// What git holds at each of the census's inputs at `commit`: one entry for each file or folder
/// that is there, with its object id.
fn inputs_at(repository: &Path, commit: &str) -> Result<String, String> {
    let mut arguments = vec!["ls-tree", commit, "--"];
    arguments.extend(INPUTS);
    git_in(repository, &arguments)
}

/// What stops the guard before any census runs: a base that the level does not keep, release tags
/// that are not origin's, and a tag whose commit states another version.
fn validate(
    repository: &Path,
    head: &Head,
    inventory: &[Release],
    keeps: &[Release],
    releases: &[Release],
) -> Vec<String> {
    let mut refusals = Vec::new();
    for release in releases {
        if !keeps.contains(release) {
            refusals.push(format!(
                "fail level {} is not a release that level {} keeps for this commit",
                release.tag, head.level
            ));
            continue;
        }
        match package_version_at(repository, &release.commit) {
            Ok(version) if version == release.version => {}
            Ok(version) => refusals.push(format!(
                "fail level {} names version {} and its commit states {version}",
                release.tag, release.version
            )),
            Err(error) => refusals.push(format!(
                "fail level {} states no version that can be read: {}",
                release.tag,
                first_line(&error)
            )),
        }
    }
    let origin = if releases.is_empty() {
        Ok(())
    } else {
        agree_with_origin(repository, inventory, &head.commit)
    };
    if let Err(error) = origin {
        refusals.push(format!("fail level {}", first_line(&error)));
    }
    refusals
}

/// The guard for `head` against `releases`, each of which has to be one that the level keeps.
pub(crate) fn against(
    repository: &Path,
    head: &Head,
    inventory: &[Release],
    releases: &[Release],
) -> Result<GuardReport, String> {
    let keeps = kept(inventory, head.level, &head.commit);
    let mut lines = Vec::new();
    if releases.is_empty() {
        lines.push(format!(
            "note no other release stands at level {}: there is nothing to compare",
            head.level
        ));
    }
    let mut refusals = validate(repository, head, inventory, &keeps, releases);
    let mut notes: Vec<String> = Vec::new();
    let mut crawl: Option<String> = None;
    let mut runs = 0;
    if refusals.is_empty() {
        // Releases that hold the same object at every input make one run of the census.
        let mut groups: Vec<(String, Vec<&Release>)> = Vec::new();
        for release in releases {
            let key = inputs_at(repository, &release.commit)?;
            match groups.iter_mut().find(|(known, _)| *known == key) {
                Some((_, members)) => members.push(release),
                None => groups.push((key, vec![release])),
            }
        }
        runs = groups.len();
        for (_, members) in &groups {
            let release = members[0];
            let report = census(
                repository,
                &CensusOptions {
                    base: release.tag.clone(),
                    head: head.commit.clone(),
                    complete: false,
                    content: false,
                    strict_base: false,
                    command_line: None,
                },
            );
            if report.exit != 0 {
                return Err(format!(
                    "the census from {} cannot be read: {}",
                    release.tag,
                    report.errors.join("; ")
                ));
            }
            crawl = crawl.or_else(|| {
                report
                    .text
                    .lines()
                    .find(|line| line.starts_with("== input command-line "))
                    .map(str::to_owned)
            });
            let (found, said) = judge(repository, head, release, &parse(&report.text))?;
            refusals.extend(found);
            notes.extend(said);
        }
        // The level's own rule, for each release: the comparison that `--in-level` makes returns
        // no line and no error.
        for release in releases {
            let mut compared = Vec::new();
            let mut sections: BTreeMap<String, Vec<String>> = BTreeMap::new();
            let mut arrivals: Vec<(String, PassedMember)> = Vec::new();
            let found = compare(
                repository,
                head,
                release,
                &mut compared,
                &mut sections,
                &mut arrivals,
            )?;
            refusals.extend(found.into_iter().map(|line| format!("fail level {line}")));
            notes.extend(compared.into_iter().map(|note| format!("note {note}")));
        }
    }
    let mut seen = BTreeSet::new();
    refusals.retain(|line| seen.insert(line.clone()));
    seen.clear();
    notes.retain(|line| seen.insert(line.clone()));
    lines.extend(crawl);
    lines.extend(notes);
    let passed = refusals.is_empty();
    lines.extend(refusals);
    lines.push(format!(
        "== guard {} releases {} runs {runs}",
        if passed { "passed" } else { "refused" },
        releases.len(),
    ));
    Ok(GuardReport {
        exit: u8::from(!passed),
        text: lines.join("\n") + "\n",
        errors: Vec::new(),
    })
}

/// One line of the census: its input, key and kind, and the line as printed.
struct Line {
    input: String,
    key: String,
    kind: String,
    text: String,
}

/// The lines of a census report that are records.
fn parse(text: &str) -> Vec<Line> {
    text.lines()
        .filter(|line| !line.starts_with("== ") && !line.starts_with("# "))
        .filter_map(|line| {
            let mut columns = line.splitn(4, '\t');
            Some(Line {
                input: columns.next()?.to_owned(),
                key: columns.next()?.to_owned(),
                kind: columns.next()?.to_owned(),
                text: line.to_owned(),
            })
        })
        .collect()
}

/// The documents of one commit that the classes read, as they stand in git.
struct Side {
    schema: Value,
    sdk: Value,
    contract: Value,
    authority: Value,
    worker: Value,
    lock: Value,
}

impl Side {
    fn at(repository: &Path, commit: &str) -> Result<Self, String> {
        Ok(Self {
            schema: json_at(repository, commit, SCHEMA_PATH)?,
            sdk: json_at(repository, commit, SDK_SCHEMA_PATH)?,
            contract: json_at(repository, commit, SDK_CONTRACT_PATH)?,
            authority: json_at(repository, commit, AUTHORITY_PATH)?,
            worker: json_at(repository, commit, WORKER_SURFACE_PATH)?,
            lock: json_at(repository, commit, LOCK_PATH)?,
        })
    }

    /// The schema of one of the two inputs that have one.
    fn schema_of(&self, input: &str) -> &Value {
        if input == "sdk" {
            &self.sdk
        } else {
            &self.schema
        }
    }
}

fn json_at(repository: &Path, commit: &str, path: &str) -> Result<Value, String> {
    let text = file_at(repository, commit, path)
        .map_err(|error| format!("{path} at {commit} cannot be read: {error}"))?
        .ok_or_else(|| format!("{commit} has no {path}"))?;
    serde_json::from_str(&text).map_err(|error| format!("{path} at {commit}: {error}"))
}

/// The class of a refusal.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Class {
    /// No class covers the line.
    None,
    One,
    Two,
    Three,
    Four,
    Five,
    Six,
    Seven,
    Eight,
    Ten,
}

impl Class {
    fn word(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::One => "1",
            Self::Two => "2",
            Self::Three => "3",
            Self::Four => "4",
            Self::Five => "5",
            Self::Six => "6",
            Self::Seven => "7",
            Self::Eight => "8",
            Self::Ten => "10",
        }
    }
}

fn definitions(schema: &Value) -> Option<&Map<String, Value>> {
    schema.get("$defs").and_then(Value::as_object)
}

fn names_in(list: Option<&Value>) -> BTreeSet<&str> {
    list.and_then(Value::as_array)
        .map(|names| names.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

/// The names of the methods that `Method` lists, from the string constant of each branch.
fn method_names(schema: &Value) -> BTreeSet<&str> {
    schema["$defs"]["Method"]["oneOf"]
        .as_array()
        .map(|branches| {
            branches
                .iter()
                .filter_map(|branch| branch["const"].as_str())
                .collect()
        })
        .unwrap_or_default()
}

/// A member of a definition that an admitted line adds, and the class that admitted it.
struct Member {
    input: String,
    definition: String,
    member: String,
    class: Class,
    line: String,
}

/// What the lines of one run admitted and what they refused.
struct Judge<'a> {
    old: &'a Side,
    new: &'a Side,
    head: &'a Head,
    /// The level of the configuration document in the release's lock.
    release_level: u64,
    /// The methods a `Method` branch adds, each with the line that admitted it.
    methods: BTreeMap<String, String>,
    /// The rows of the authority table that the lines add.
    rows: BTreeSet<String>,
    members: Vec<Member>,
    /// The `members` rows of the configuration store that the lines add.
    section_rows: BTreeSet<String>,
    /// What a person has to decide, which the guard cannot.
    notes: Vec<String>,
    refused: Vec<(Class, String)>,
}

/// What the census's lines of one run mean, against the two commits' documents.
fn judge(
    repository: &Path,
    head: &Head,
    release: &Release,
    lines: &[Line],
) -> Result<(Vec<String>, Vec<String>), String> {
    let (old, new) = (
        Side::at(repository, &release.commit)?,
        Side::at(repository, &head.commit)?,
    );
    let mut judge = Judge {
        old: &old,
        new: &new,
        head,
        release_level: configuration_level_at(repository, &release.commit)?,
        methods: BTreeMap::new(),
        rows: BTreeSet::new(),
        members: Vec::new(),
        section_rows: BTreeSet::new(),
        notes: Vec::new(),
        refused: Vec::new(),
    };
    // The lines of the two schemas say which members and methods the classes add, and the other
    // inputs are read against that.
    let schemas = |line: &&Line| line.input == "protocol" || line.input == "sdk";
    for line in lines.iter().filter(schemas) {
        judge.line(line);
    }
    for line in lines.iter().filter(|line| !schemas(line)) {
        judge.line(line);
    }
    judge.groups();
    for line in lines.iter().filter(schemas) {
        if line.kind == "definition changed" {
            judge.removal(line);
        }
    }
    let refusals = judge
        .refused
        .into_iter()
        .map(|(class, line)| format!("fail {} {line}", class.word()))
        .collect();
    Ok((refusals, judge.notes))
}

impl Judge<'_> {
    fn refuse(&mut self, class: Class, line: &str) {
        let entry = (class, line.to_owned());
        if !self.refused.contains(&entry) {
            self.refused.push(entry);
        }
    }

    fn line(&mut self, line: &Line) {
        if line.kind == "text" {
            return;
        }
        let verdict = match (line.input.as_str(), line.kind.as_str()) {
            ("protocol", "definition added") => self.new_definition(&line.key),
            ("protocol", "root-entry added") => self.new_root_entry(&line.key),
            ("protocol" | "sdk", "walker added") => self.walker(line),
            // Judged by the removal rule once every other line is read.
            ("protocol" | "sdk", "definition changed") => Ok(()),
            ("method-authority", "added") => self.new_row(&line.key),
            ("method-authority", "changed") if line.key == "method_count" => Ok(()),
            ("package-contract", "added" | "changed") => self.contract(&line.key),
            ("lock", "added" | "changed") if line.key.starts_with("store:") => self.store(line),
            ("lock", "added" | "removed" | "changed") if line.key.starts_with("named:") => {
                self.named(line)
            }
            ("reach", "not listed") => self.unread_store(&line.key),
            // Class 9: a limit that the release lacks; a changed or removed limit has no class.
            ("limits", "added") => Ok(()),
            ("plugin-host", "added") => self.plugin_host(),
            _ => Err(Class::None),
        };
        if let Err(class) = verdict {
            self.refuse(class, &line.text);
        }
    }

    /// Class 1: a definition that the release lacks.
    fn new_definition(&self, name: &str) -> Result<(), Class> {
        let (old, new) = (definitions(&self.old.schema), definitions(&self.new.schema));
        if old.is_some_and(|old| !old.contains_key(name))
            && new.is_some_and(|new| new.contains_key(name))
        {
            Ok(())
        } else {
            Err(Class::One)
        }
    }

    /// Class 1: an entry of the root's properties that names a definition the release lacks.
    fn new_root_entry(&self, key: &str) -> Result<(), Class> {
        let named = key
            .strip_prefix("$root.")
            .and_then(|entry| self.new.schema["properties"][entry]["$ref"].as_str())
            .and_then(|target| target.strip_prefix("#/$defs/"));
        match named {
            Some(name) if self.new_definition(name).is_ok() => Ok(()),
            _ => Err(Class::One),
        }
    }

    /// The lines of the walker: a variant of `Method`, a member, or a root.
    fn walker(&mut self, line: &Line) -> Result<(), Class> {
        let Some((at, detail)) = line.key.split_once('|') else {
            return Err(Class::None);
        };
        if let Some(method) = at.strip_prefix("Method#const:") {
            if line.input != "protocol" || detail != "a variant" {
                return Err(Class::None);
            }
            let (old, new) = (
                method_names(&self.old.schema),
                method_names(&self.new.schema),
            );
            if old.contains(method) || !new.contains(method) {
                return Err(Class::Two);
            }
            self.methods.insert(method.to_owned(), line.text.clone());
            return Ok(());
        }
        if detail == "a member" {
            let Some((definition, member)) = at.split_once('.') else {
                return Err(Class::None);
            };
            let class = match (line.input.as_str(), definition) {
                ("sdk", _) => Class::Seven,
                (_, CONFIGURATION_DOCUMENT) => Class::Six,
                _ => Class::Three,
            };
            self.member(line, definition, member, class)?;
            self.members.push(Member {
                input: line.input.clone(),
                definition: definition.to_owned(),
                member: member.to_owned(),
                class,
                line: line.text.clone(),
            });
            return Ok(());
        }
        if detail.starts_with("a root") && line.input == "protocol" {
            return self.new_definition(at);
        }
        Err(Class::None)
    }

    /// An optional member that the release's definition lacks; for class 3 the definition is read-only
    /// metadata, and for class 6 the member is a section that the build lists above the release's
    /// level.
    fn member(
        &self,
        line: &Line,
        definition: &str,
        member: &str,
        class: Class,
    ) -> Result<(), Class> {
        let (old, new) = (
            &self.old.schema_of(&line.input)["$defs"][definition],
            &self.new.schema_of(&line.input)["$defs"][definition],
        );
        let absent = old.is_object() && old["properties"].get(member).is_none();
        let optional = !names_in(new.get("required")).contains(member);
        let allowed = match class {
            Class::Three => old[READ_ONLY_METADATA] == Value::Bool(true),
            Class::Six => self
                .head
                .sections
                .iter()
                .any(|(section, level)| section == member && *level > self.release_level),
            _ => true,
        };
        if absent && optional && allowed {
            Ok(())
        } else {
            Err(class)
        }
    }

    /// Class 2: a row of the authority table for a method that `Method` gains.
    fn new_row(&mut self, key: &str) -> Result<(), Class> {
        match key.strip_prefix("methods:") {
            Some(method) if self.methods.contains_key(method) => {
                self.rows.insert(method.to_owned());
                Ok(())
            }
            _ => Err(Class::None),
        }
    }

    /// Class 7: the SDK version rises and the arrivals only grow.
    fn contract(&self, key: &str) -> Result<(), Class> {
        let (old, new) = (&self.old.contract, &self.new.contract);
        match key {
            "sdk_version" => {
                let version = |contract: &Value| {
                    contract["sdk_version"]
                        .as_str()
                        .map(|text| {
                            text.split('.')
                                .map(|part| part.parse::<u64>().ok())
                                .collect::<Option<Vec<u64>>>()
                        })
                        .unwrap_or(None)
                };
                match (version(old), version(new)) {
                    (Some(old), Some(new)) if new > old => Ok(()),
                    _ => Err(Class::Seven),
                }
            }
            "arrivals" => {
                let (old, new) = (arrivals(old), arrivals(new));
                if old.iter().all(|arrival| new.contains(arrival)) {
                    Ok(())
                } else {
                    Err(Class::Seven)
                }
            }
            _ => Err(Class::None),
        }
    }

    /// A line of a store of the lock. A store that the release lacks is class 5; for one it has, the
    /// raise of `reads_through` is class 4, and the `level` and the `members` rows of the
    /// configuration store belong to class 6, which reads them once every line is in. Every other
    /// member, and every pin line, is refused.
    fn store(&mut self, line: &Line) -> Result<(), Class> {
        let (store, member) = line.key.split_once('#').ok_or(Class::None)?;
        let (scope, name) = store
            .strip_prefix("store:")
            .and_then(|entry| entry.split_once('/'))
            .ok_or(Class::None)?;
        let Some(before) = find_store(&self.old.lock, scope, name) else {
            return self.new_store(line, scope, name);
        };
        match member {
            "reads_through" => {
                let after = find_store(&self.new.lock, scope, name).ok_or(Class::Four)?;
                let through = |store: &Value| {
                    store["entry"]["reads_through"]
                        .as_u64()
                        .or_else(|| store["entry"]["version"].as_u64())
                };
                if through(after) > through(before) {
                    Ok(())
                } else {
                    Err(Class::Four)
                }
            }
            "level" if name == CONFIGURATION_STORE => Ok(()),
            _ if name == CONFIGURATION_STORE => match member.strip_prefix("members:") {
                Some(row) if line.kind == "added" => {
                    self.section_rows.insert(row.to_owned());
                    Ok(())
                }
                _ => Err(Class::None),
            },
            _ => Err(Class::None),
        }
    }

    /// Class 5: a store that the release lacks, at version 1 and migrating from 0, with a scope and a
    /// way of recording its version.
    fn new_store(&mut self, line: &Line, scope: &str, name: &str) -> Result<(), Class> {
        let entry = find_store(&self.new.lock, scope, name).map(|store| &store["entry"]);
        let stated = entry.is_some_and(|entry| {
            entry["version"] == 1
                && entry["migrates_from"] == 0
                && entry["scope"]
                    .as_str()
                    .is_some_and(|scope| !scope.is_empty())
                && entry["recording"].is_object()
        });
        if line.kind == "added" && stated {
            self.said_new_store(scope, name);
            Ok(())
        } else {
            Err(Class::Five)
        }
    }

    /// The note for a store that arrived after the release: the register of what a host loses when
    /// it returns to an earlier release is not in the repository, so a person reads it.
    fn said_new_store(&mut self, scope: &str, name: &str) {
        let note = format!(
            "note new store {scope}/{name} at version 1: a store of its own that an earlier release of the level ignores; the register of what a host loses on a return has to name it"
        );
        if !self.notes.contains(&note) {
            self.notes.push(note);
        }
    }

    /// Class 5: the reach input says that a release lacks a store of the head's, which is a new
    /// store where the head has it at version 1.
    fn unread_store(&mut self, key: &str) -> Result<(), Class> {
        let (scope, name) = key
            .split_once(" group ")
            .and_then(|(store, _)| store.split_once('/'))
            .ok_or(Class::None)?;
        let entry = find_store(&self.new.lock, scope, name).map(|store| &store["entry"]);
        if entry.is_some_and(|entry| entry["version"] == 1 && entry["migrates_from"] == 0) {
            self.said_new_store(scope, name);
            Ok(())
        } else {
            Err(Class::Five)
        }
    }

    /// Class 8: a line of a `named` entry that the release lacks.
    fn named(&self, line: &Line) -> Result<(), Class> {
        let entry = line
            .key
            .strip_prefix("named:")
            .and_then(|rest| rest.rsplit_once('#'))
            .and_then(|(entry, _)| entry.split_once('/'));
        let Some((scope, path)) = entry else {
            return Err(Class::None);
        };
        let listed = self.old.lock["named"].as_array().is_some_and(|entries| {
            entries
                .iter()
                .any(|entry| entry["scope"] == scope && entry["path"] == path)
        });
        if listed || line.kind != "added" {
            Err(Class::Eight)
        } else {
            Ok(())
        }
    }

    /// Class 10: a plugin host name that the release lacks, where neither revision's worker table
    /// differs in its root lists.
    fn plugin_host(&self) -> Result<(), Class> {
        let roots = |side: &Side| {
            (
                side.worker["surface_roots"].clone(),
                side.worker["peer_roots"].clone(),
            )
        };
        if roots(self.old) == roots(self.new) {
            Ok(())
        } else {
            Err(Class::Ten)
        }
    }

    /// What several lines say together: every added method has its row and the count that fits,
    /// every new section has its row and the level it brings, every SDK arrival is listed.
    fn groups(&mut self) {
        let old_count = self.old.authority["method_count"].as_u64();
        let new_count = self.new.authority["method_count"].as_u64();
        let methods: Vec<(String, String)> = self
            .methods
            .iter()
            .map(|(name, line)| (name.clone(), line.clone()))
            .collect();
        let counted = old_count.zip(new_count).is_some_and(|(old, new)| {
            old + u64::try_from(methods.len()).unwrap_or(u64::MAX) == new
        });
        for (method, line) in &methods {
            if !self.rows.contains(method) || !counted {
                self.refuse(Class::Two, line);
            }
        }
        let sections: Vec<(String, String)> = self
            .members
            .iter()
            .filter(|member| member.class == Class::Six)
            .map(|member| (member.member.clone(), member.line.clone()))
            .collect();
        let level_of = |section: &str| {
            self.head
                .sections
                .iter()
                .find(|(name, _)| name == section)
                .map(|(_, level)| *level)
        };
        let configuration = |side: &Side| {
            side.lock["stores"].as_array().and_then(|stores| {
                stores
                    .iter()
                    .find(|store| store["entry"]["store"] == CONFIGURATION_STORE)
                    .cloned()
            })
        };
        let new_store = configuration(self.new);
        let highest = sections.iter().filter_map(|(name, _)| level_of(name)).max();
        let level_rises = new_store
            .as_ref()
            .and_then(|store| store["level"].as_u64())
            .zip(highest)
            .is_some_and(|(level, highest)| level == highest);
        for (section, line) in &sections {
            let row = new_store.as_ref().and_then(|store| {
                store["members"]
                    .as_array()?
                    .iter()
                    .find(|row| row["member"] == section.as_str())
                    .and_then(|row| row["level"].as_u64())
            });
            if !self.section_rows.contains(section) || row != level_of(section) || !level_rises {
                self.refuse(Class::Six, line);
            }
        }
        let new_arrivals = arrivals(&self.new.contract);
        let old_arrivals = arrivals(&self.old.contract);
        let listed: Vec<(String, String, String)> = self
            .members
            .iter()
            .filter(|member| member.class == Class::Seven)
            .map(|member| {
                (
                    member.definition.clone(),
                    member.member.clone(),
                    member.line.clone(),
                )
            })
            .collect();
        for (definition, member, line) in &listed {
            let entry = new_arrivals.iter().find(|arrival| {
                arrival["definition"] == definition.as_str() && arrival["member"] == member.as_str()
            });
            if entry.is_none_or(|entry| old_arrivals.contains(entry)) {
                self.refuse(Class::Seven, line);
            }
        }
        // An arrival that no member line of the run accounts for is a change the classes do not name.
        for arrival in &new_arrivals {
            if !old_arrivals.contains(arrival)
                && !listed.iter().any(|(definition, member, _)| {
                    arrival["definition"] == definition.as_str()
                        && arrival["member"] == member.as_str()
                })
            {
                self.refuse(
                    Class::Seven,
                    &format!("package-contract\tarrivals\t{arrival}"),
                );
            }
        }
    }

    /// The removal rule for a `definition changed` line: the two raw definitions, without
    /// annotations and with what the admitted classes add taken out of the commit's, are equal.
    fn removal(&mut self, line: &Line) {
        let name = line.key.as_str();
        let (Some(old), Some(new)) = (
            self.old.schema_of(&line.input)["$defs"].get(name),
            self.new.schema_of(&line.input)["$defs"].get(name),
        ) else {
            self.refuse(Class::None, &line.text);
            return;
        };
        let mut remainder = strip(new, false);
        let mut class = Class::None;
        if line.input == "protocol" && name == "Method" && !self.methods.is_empty() {
            class = Class::Two;
            if let Some(branches) = remainder.get_mut("oneOf").and_then(Value::as_array_mut) {
                branches.retain(|branch| {
                    !branch["const"]
                        .as_str()
                        .is_some_and(|method| self.methods.contains_key(method))
                });
            }
        }
        for member in &self.members {
            if member.input == line.input && member.definition == name {
                class = member.class;
                if let Some(properties) = remainder
                    .get_mut("properties")
                    .and_then(Value::as_object_mut)
                {
                    properties.remove(&member.member);
                }
            }
        }
        if strip(old, false) != remainder {
            self.refuse(class, &line.text);
        }
    }
}

/// The arrivals that a package contract lists.
fn arrivals(contract: &Value) -> Vec<Value> {
    contract["arrivals"].as_array().cloned().unwrap_or_default()
}

/// The store of the lock that has this scope and name.
fn find_store<'a>(lock: &'a Value, scope: &str, name: &str) -> Option<&'a Value> {
    lock["stores"]
        .as_array()?
        .iter()
        .find(|store| store["entry"]["scope"] == scope && store["entry"]["store"] == name)
}
