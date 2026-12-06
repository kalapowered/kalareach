//! The lock input: `stored-formats.lock` read as raw JSON at both commits, and the reach of the head's
//! stores over the releases of the base's level.
//!
//! The lock is read before any typed parser, so a member that the code does not know is a line and
//! never lost. The input `lock` prints one line for each member that differs:
//!
//! * `format` at the top level;
//! * for each store, `store:<scope>/<store>` joined with `#` and the member's name: `#scope`,
//!   `#path`, `#recording`, `#version`, `#migrates_from`, `#reads_through`, `#digest` and `#kept`,
//!   and, for a store whose document has levels, `#level`, `#near_miss` and `#members:<member>`,
//!   which holds the whole row of that member;
//! * for a store that a release reads through, the pin beside its entry: `#promise/<item name>` for
//!   each item of the store's `promise`, which holds that item's digest or floor, and `#permitted`,
//!   which holds the whole record of the one item the next version may change. A promise that is
//!   no object makes the lock unreadable (exit 2);
//! * for each `named` entry, `named:<scope>/<path>` joined with `#` and one of its six fields:
//!   `#scope`, `#path`, `#reason`, `#children`, `#opaque` and `#databases`. A `reason` is a text for
//!   a person and no code reads it, so its line has the kind `text`.
//!
//! `stores` and `named` are containers: they print their keyed records and no line of their own, so a
//! release that reads a store further (`reads_through`) moves that store's line alone. A store's
//! `scope` and its name, and a named entry's `scope` and `path`, make the key. A change of one of
//! them prints the removal of every line of the old record and the addition of every line of the new
//! one, and no other line; a change of any other member prints exactly its own line. A store and a
//! named entry can have one scope and name (the committed lock has three such pairs, such as
//! `environment/backup`), which is why each key starts with its kind: the lines of the two never
//! share a key, and the census prints both where both change together.
//!
//! A member the census does not know, at any level above a value it prints whole, is a line of kind
//! `member`. Its key is the member's location: `/<member>` for the lock, `/stores[<key>]/<member>`
//! for a store, `/stores[<key>]/entry/<member>` for the store's entry and `/named[<key>]/<member>`
//! for a named entry. In a location each name (a member, a scope, a store, a path) is written with
//! `%`, `/`, `[` and `]` as `%25`, `%2F`, `%5B` and `%5D`, so that two places never give one text. The value of each side enters the digest as `{"present": false}` where the
//! member is absent and as `{"present": true, "value": <the value>}` where it is there, so that a
//! member that is absent and one that is `null` are never one identity. A line of a known member
//! reads an absent side as `null`, and its kind (`added`, `removed` or `changed`) says which side
//! lacks it. A `reason` is the one member whose kind is `text` in every case, so its kind cannot say
//! that: where a named entry has a `reason` it must be a text, and a `null` or another value makes
//! the lock unreadable (exit 2).
//!
//! The input `reach` reads the lock of every release of the base's level, as `kept` lists them, and
//! puts the releases whose stores have the same version, `migrates_from` and `reads_through` in one
//! group, numbered from 1 in the order of each group's first tag. A header `== group <id> tags <n>
//! first <tag>` follows the input's line for each group. For each group and each store of the head's
//! lock, in the order of the stores, the input prints a line keyed `<scope>/<store> group <id>`:
//!
//! * `not listed` where the group's lock does not list the store;
//! * `reach` where the head writes the store above the highest version the group reads, which is the
//!   larger of its `version` and its `reads_through`: a return to the group's release finds a store
//!   that the release cannot read;
//! * `update` where the version that the group writes is outside the range the head reads, from its
//!   `migrates_from` to the larger of its `version` and its `reads_through`: an update from the
//!   group's release finds a store that the head cannot read.
//!
//! The digest of each is over the group's range and the head's, so a decision about one group does
//! not carry over to another. The group ids follow the order of the releases' tags, which for tags of
//! one version is the order of their commit hashes and says nothing of their age: a new tag can
//! renumber the groups, so an id means something within one run only. Each test reads one end of a
//! range: `reach` compares the head's version with the highest version the group reads, and `update`
//! compares the group's version with the head's range, and neither asks whether the head's own
//! version lies below the group's `migrates_from`. This is numerical reach. It is not the whole check that an update or a
//! return makes, which also reads the paths a target keeps, the way a store records its version and
//! the policies of an organisation.
//!
//! `--lock-range <base commit> <head commit>` reads the lock alone over any two commits, with no
//! release between them: the lines of the input `lock`, then one line `# store <scope>/<store>
//! <added|removed|changed> version <version> migrates_from <number> reads_through <number or none>
//! digest <digest>` for each store that differs, which gives the values at the head (at the base for
//! a store that is gone), and the counts. A store is named where one of its own lines differs: the
//! order of the rows of a document's members alone is no difference. It exits 2 when a commit is not
//! a commit, when the lock is absent at either or cannot be read, when two lines share an identity,
//! and when a value of that line (a store's name, version, `migrates_from`, `reads_through` or digest)
//! is empty or holds a space or a control character, since it could end the line.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{Map, Value, json};

use super::{
    CensusKind, CensusLine, CensusReport, Commits, Group, ReadInput, change_kind, check_identities,
    count_lines, resolve, short,
};
use crate::in_level::LOCK_PATH;
use crate::releases::file_at;

/// The members of a store's entry that print.
const ENTRY_MEMBERS: [&str; 6] = [
    "scope",
    "path",
    "recording",
    "version",
    "migrates_from",
    "reads_through",
];

/// The members of a store's record, beside its entry, its rows of members and its promise, that
/// print.
const STORE_MEMBERS: [&str; 5] = ["digest", "kept", "level", "near_miss", "permitted"];

/// The members of a named entry.
const NAMED_MEMBERS: [&str; 6] = ["scope", "path", "reason", "children", "opaque", "databases"];

/// A member that prints, with its value as the lock holds it.
struct Member {
    value: Value,
    /// A text for a person: its line has the kind `text`.
    text: bool,
}

/// What one lock prints.
#[derive(Default)]
struct Flat {
    /// The members that print, by key.
    members: BTreeMap<String, Member>,
    /// The members the census does not know, by location.
    unknown: BTreeMap<String, Value>,
    /// Each store's whole record, by key.
    stores: BTreeMap<String, Value>,
}

impl Flat {
    fn put(&mut self, key: String, value: &Value, text: bool) -> Result<(), String> {
        let member = Member {
            value: value.clone(),
            text,
        };
        match self.members.insert(key.clone(), member) {
            Some(_) => Err(format!("two members of the lock print the key {key}")),
            None => Ok(()),
        }
    }

    /// Notes each member of `map` that is not in `known`. A location is written so that two
    /// places never give one text, which `part` sees to, and so none is lost to another.
    fn note_unknown(&mut self, location: &str, map: &Map<String, Value>, known: &[&str]) {
        for (name, value) in map {
            if !known.contains(&name.as_str()) {
                self.unknown
                    .insert(format!("{location}/{}", part(name)), value.clone());
            }
        }
    }
}

/// A name as one part of a location: `%`, `/`, `[` and `]` are written as `%` and two hexadecimal
/// digits, so that no name can hold the separators of a location.
pub(super) fn part(name: &str) -> String {
    name.replace('%', "%25")
        .replace('/', "%2F")
        .replace('[', "%5B")
        .replace(']', "%5D")
}

fn object<'a>(value: &'a Value, what: &str) -> Result<&'a Map<String, Value>, String> {
    value
        .as_object()
        .ok_or_else(|| format!("{what} is not an object"))
}

fn text_of<'a>(map: &'a Map<String, Value>, member: &str, what: &str) -> Result<&'a str, String> {
    map.get(member)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{what} has no {member} that is a text"))
}

/// The records of the list `member` of the lock; none where the lock has no such member.
fn records<'a>(
    lock: &'a Map<String, Value>,
    member: &str,
) -> Result<Vec<&'a Map<String, Value>>, String> {
    let Some(list) = lock.get(member) else {
        return Ok(Vec::new());
    };
    let list = list
        .as_array()
        .ok_or_else(|| format!("{member} is not a list"))?;
    list.iter()
        .map(|record| object(record, &format!("a record of {member}")))
        .collect()
}

/// The scope and the name of a store, from its entry.
fn store_parts(entry: &Map<String, Value>) -> Result<(&str, &str), String> {
    Ok((
        text_of(entry, "scope", "a store's entry")?,
        text_of(entry, "store", "a store's entry")?,
    ))
}

/// The key of a store, from its entry: `<scope>/<store>`.
fn store_key(entry: &Map<String, Value>) -> Result<String, String> {
    let (scope, store) = store_parts(entry)?;
    Ok(format!("{scope}/{store}"))
}

fn entry_of(record: &Map<String, Value>) -> Result<&Map<String, Value>, String> {
    let entry = record.get("entry").ok_or("a store has no entry")?;
    object(entry, "a store's entry")
}

fn flatten(lock: &Value) -> Result<Flat, String> {
    let root = object(lock, "the lock")?;
    let mut flat = Flat::default();
    if let Some(format) = root.get("format") {
        flat.put("format".to_owned(), format, false)?;
    }
    flat.note_unknown("", root, &["format", "stores", "named"]);
    let (mut store_keys, mut named_keys) = (BTreeSet::new(), BTreeSet::new());
    for record in records(root, "stores")? {
        let entry = entry_of(record)?;
        let (scope, name) = store_parts(entry)?;
        let key = format!("{scope}/{name}");
        if !store_keys.insert(key.clone()) {
            return Err(format!("the lock names the store {key} twice"));
        }
        for name in ENTRY_MEMBERS {
            if let Some(value) = entry.get(name) {
                flat.put(format!("store:{key}#{name}"), value, false)?;
            }
        }
        for name in STORE_MEMBERS {
            if let Some(value) = record.get(name) {
                flat.put(format!("store:{key}#{name}"), value, false)?;
            }
        }
        if let Some(promise) = record.get("promise") {
            let promise = promise
                .as_object()
                .ok_or_else(|| format!("the promise of {key} is not an object"))?;
            for (item, value) in promise {
                flat.put(format!("store:{key}#promise/{item}"), value, false)?;
            }
        }
        // The record as the lines see it: the rows of its members by member, so that their order
        // alone is no difference.
        let mut seen = record.clone();
        if let Some(rows) = record.get("members") {
            let rows = rows
                .as_array()
                .ok_or_else(|| format!("the members of {key} are not a list"))?;
            let mut by_member = Map::new();
            for row in rows {
                let member = row.get("member").and_then(Value::as_str).ok_or_else(|| {
                    format!("a row of the members of {key} has no member that is a text")
                })?;
                flat.put(format!("store:{key}#members:{member}"), row, false)?;
                by_member.insert(member.to_owned(), row.clone());
            }
            seen.insert("members".to_owned(), Value::Object(by_member));
        }
        let location = format!("/stores[{}/{}]", part(scope), part(name));
        flat.note_unknown(
            &location,
            record,
            &[
                "entry",
                "members",
                "promise",
                "digest",
                "kept",
                "level",
                "near_miss",
                "permitted",
            ],
        );
        let mut known = vec!["store"];
        known.extend(ENTRY_MEMBERS);
        flat.note_unknown(&format!("{location}/entry"), entry, &known);
        flat.stores.insert(key, Value::Object(seen));
    }
    for record in records(root, "named")? {
        let (scope, path) = (
            text_of(record, "scope", "a named entry")?,
            text_of(record, "path", "a named entry")?,
        );
        let key = format!("{scope}/{path}");
        if !named_keys.insert(key.clone()) {
            return Err(format!("the lock names {key} twice"));
        }
        // A reason is a text for a person. Where it is there it is a text, so that a reason that is
        // absent and one that is `null` are never two readings of one line.
        if record
            .get("reason")
            .is_some_and(|reason| !reason.is_string())
        {
            return Err(format!("the reason of the named entry {key} is not a text"));
        }
        for name in NAMED_MEMBERS {
            if let Some(value) = record.get(name) {
                flat.put(format!("named:{key}#{name}"), value, name == "reason")?;
            }
        }
        flat.note_unknown(
            &format!("/named[{}/{}]", part(scope), part(path)),
            record,
            &NAMED_MEMBERS,
        );
    }
    Ok(flat)
}

/// The value of one side of a member the census does not know, with the presence kept apart from
/// `null`.
pub(super) fn presence(value: Option<&Value>) -> Value {
    match value {
        Some(value) => json!({ "present": true, "value": value }),
        None => json!({ "present": false }),
    }
}

/// A line for each member that `old` and `new` have differently.
fn lock_lines(old: &Flat, new: &Flat) -> Vec<CensusLine> {
    let mut lines = Vec::new();
    let keys: BTreeSet<&String> = old.members.keys().chain(new.members.keys()).collect();
    for key in keys {
        let (before, after) = (old.members.get(key), new.members.get(key));
        let (old_value, new_value) = (before.map(|m| &m.value), after.map(|m| &m.value));
        let Some(mut kind) = change_kind(Group::Plain, old_value, new_value) else {
            continue;
        };
        if before.or(after).is_some_and(|member| member.text) {
            kind = CensusKind::Text;
        }
        lines.push(CensusLine::new(
            "lock",
            key.clone(),
            kind,
            old_value,
            new_value,
        ));
    }
    let locations: BTreeSet<&String> = old.unknown.keys().chain(new.unknown.keys()).collect();
    for location in locations {
        let (before, after) = (old.unknown.get(location), new.unknown.get(location));
        if before != after {
            lines.push(CensusLine::new(
                "lock",
                location.clone(),
                CensusKind::Member,
                Some(&presence(before)),
                Some(&presence(after)),
            ));
        }
    }
    lines
}

/// What a store's record says of itself, for the line that `--lock-range` prints. A value that is
/// empty or holds a space or a control character cannot stand in a line of words, and is refused:
/// it could end the line and begin another.
fn summary(key: &str, kind: &str, record: &Value) -> Result<String, String> {
    let entry = record.get("entry");
    let of = |member: &str| entry.and_then(|entry| entry.get(member));
    let fits =
        |text: &str| !text.is_empty() && !text.chars().any(|c| c.is_whitespace() || c.is_control());
    if !fits(key) {
        return Err(format!(
            "the store {key:?} cannot stand in a line of the range"
        ));
    }
    let show = |what: &str, value: Option<&Value>| {
        let text = match value {
            Some(Value::String(text)) => text.clone(),
            Some(other) => other.to_string(),
            None => "none".to_owned(),
        };
        if fits(&text) {
            Ok(text)
        } else {
            Err(format!(
                "the {what} of the store {key} cannot stand in a line of the range: {text:?}"
            ))
        }
    };
    Ok(format!(
        "# store {key} {kind} version {} migrates_from {} reads_through {} digest {}",
        show("version", of("version"))?,
        show("migrates_from", of("migrates_from"))?,
        show("reads_through", of("reads_through"))?,
        show("digest", record.get("digest"))?,
    ))
}

/// A line for each store that `old` and `new` have differently, as their lines see them.
fn store_summaries(old: &Flat, new: &Flat) -> Result<Vec<String>, String> {
    let keys: BTreeSet<&String> = old.stores.keys().chain(new.stores.keys()).collect();
    let mut lines = Vec::new();
    for key in keys {
        lines.extend(match (old.stores.get(key), new.stores.get(key)) {
            (None, Some(record)) => Some(summary(key, "added", record)?),
            (Some(record), None) => Some(summary(key, "removed", record)?),
            (Some(before), Some(after)) if before != after => Some(summary(key, "changed", after)?),
            _ => None,
        });
    }
    Ok(lines)
}

/// What a store's versions say: the lowest version it reads, the version it writes and, for a store
/// that is read through, the highest version it reads without writing.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Range {
    migrates_from: u64,
    version: u64,
    reads_through: Option<u64>,
}

impl Range {
    /// The highest version read.
    fn highest(self) -> u64 {
        self.reads_through
            .map_or(self.version, |through| through.max(self.version))
    }

    fn json(self) -> Value {
        let mut range = json!({ "migrates_from": self.migrates_from, "version": self.version });
        if let Some(through) = self.reads_through {
            range["reads_through"] = json!(through);
        }
        range
    }
}

/// The range of each store of a lock, by key.
fn ranges_of(lock: &Value) -> Result<BTreeMap<String, Range>, String> {
    let root = object(lock, "the lock")?;
    let mut ranges = BTreeMap::new();
    for record in records(root, "stores")? {
        let entry = entry_of(record)?;
        let key = store_key(entry)?;
        let number = |member: &str| {
            entry
                .get(member)
                .and_then(Value::as_u64)
                .ok_or_else(|| format!("the store {key} has no {member} that is a number"))
        };
        let reads_through = match entry.get("reads_through") {
            None => None,
            Some(_) => Some(number("reads_through")?),
        };
        let range = Range {
            migrates_from: number("migrates_from")?,
            version: number("version")?,
            reads_through,
        };
        if ranges.insert(key.clone(), range).is_some() {
            return Err(format!("the lock names {key} twice"));
        }
    }
    Ok(ranges)
}

/// The releases whose stores have the same ranges.
struct Cluster {
    ranges: BTreeMap<String, Range>,
    tags: Vec<String>,
}

impl Commits<'_> {
    fn lock_at(&self, commit: &str, side: &str) -> Result<(String, Value), String> {
        let text = file_at(self.repository, commit, LOCK_PATH)
            .map_err(|error| {
                format!(
                    "{LOCK_PATH} cannot be read at the {side} {}: {error}",
                    short(commit)
                )
            })?
            .ok_or_else(|| format!("{LOCK_PATH} is absent at the {side} {}", short(commit)))?;
        let lock = serde_json::from_str(&text).map_err(|error| {
            format!(
                "{LOCK_PATH} at the {side} {} is not JSON: {error}",
                short(commit)
            )
        })?;
        Ok((text, lock))
    }

    /// The lines of the lock and the detail of the read, and what each commit's lock holds.
    fn lock_difference(&self) -> Result<(ReadInput, Flat, Flat), String> {
        let (old_text, old) = self.lock_at(self.base, "base")?;
        let (new_text, new) = self.lock_at(self.head, "head")?;
        let (old, new) = (flatten(&old)?, flatten(&new)?);
        let read = ReadInput {
            detail: self.detail(LOCK_PATH, &old_text, &new_text),
            lines: lock_lines(&old, &new),
            comments: Vec::new(),
            headers: Vec::new(),
        };
        Ok((read, old, new))
    }

    pub(super) fn lock(&self) -> Result<ReadInput, String> {
        self.lock_difference().map(|(read, ..)| read)
    }

    /// The reach of the head's stores over the releases of the base's level.
    pub(super) fn reach(&self) -> Result<ReadInput, String> {
        let (_, head) = self.lock_at(self.head, "head")?;
        let head = ranges_of(&head)?;
        let mut clusters: Vec<Cluster> = Vec::new();
        for release in self.releases {
            let (_, lock) = self.lock_at(&release.commit, &release.tag)?;
            let ranges = ranges_of(&lock)?;
            match clusters.iter_mut().find(|cluster| cluster.ranges == ranges) {
                Some(cluster) => cluster.tags.push(release.tag.clone()),
                None => clusters.push(Cluster {
                    ranges,
                    tags: vec![release.tag.clone()],
                }),
            }
        }
        let mut headers = Vec::new();
        let mut lines = Vec::new();
        for (index, cluster) in clusters.iter().enumerate() {
            let id = index + 1;
            headers.push(format!(
                "== group {id} tags {} first {}",
                cluster.tags.len(),
                cluster.tags[0]
            ));
            for (key, now) in &head {
                let line = |kind: CensusKind, before: Option<&Value>| {
                    CensusLine::new(
                        "reach",
                        format!("{key} group {id}"),
                        kind,
                        before,
                        Some(&now.json()),
                    )
                };
                match cluster.ranges.get(key) {
                    None => lines.push(line(CensusKind::NotListed, None)),
                    Some(then) => {
                        let before = then.json();
                        if now.version > then.highest() {
                            lines.push(line(CensusKind::Reach, Some(&before)));
                        }
                        if !(now.migrates_from..=now.highest()).contains(&then.version) {
                            lines.push(line(CensusKind::Update, Some(&before)));
                        }
                    }
                }
            }
        }
        Ok(ReadInput {
            detail: format!(
                "numerical reach of {LOCK_PATH} at {} over {} releases of the base's level in {} groups",
                short(self.head),
                self.releases.len(),
                clusters.len()
            ),
            lines,
            comments: Vec::new(),
            headers,
        })
    }
}

/// The lock alone over two commits that need be no release.
pub fn lock_range(repository: &Path, base: &str, head: &str) -> CensusReport {
    let refused = |error: String| CensusReport {
        exit: 2,
        text: format!(
            "== error {}\n== lock-range end exit 2\n",
            error.lines().next().unwrap_or(&error)
        ),
        errors: vec![error],
    };
    let (base, head) = match (resolve(repository, base), resolve(repository, head)) {
        (Ok(base), Ok(head)) => (base, head),
        (Err(error), _) | (_, Err(error)) => return refused(error),
    };
    let commits = Commits {
        repository,
        base: &base,
        head: &head,
        releases: &[],
        command_line: None,
    };
    let mut out = vec![format!("== lock-range base {base} head {head}")];
    let found = commits.lock_difference().and_then(|(read, old, new)| {
        let stores = store_summaries(&old, &new)?;
        Ok((read, stores))
    });
    let (read, stores) = match found {
        Ok(found) => found,
        Err(error) => {
            out.push("== input lock failed".to_owned());
            out.push(format!(
                "== error {}",
                error.lines().next().unwrap_or(&error)
            ));
            out.push("== lock-range end exit 2".to_owned());
            return CensusReport {
                exit: 2,
                text: out.join("\n") + "\n",
                errors: vec![error],
            };
        }
    };
    let records: Vec<String> = read.lines.iter().map(CensusLine::render).collect();
    let checked = check_identities(&records);
    out.push(format!("== input lock read {}", read.detail));
    if checked.is_ok() {
        out.extend(records);
        out.extend(stores);
        out.extend(count_lines("lock", &read.lines));
    }
    let (exit, errors) = match checked {
        Ok(()) => (0, Vec::new()),
        Err(error) => {
            out.push(format!(
                "== error {}",
                error.lines().next().unwrap_or(&error)
            ));
            (2, vec![error])
        }
    };
    out.push(format!("== lock-range end exit {exit}"));
    CensusReport {
        exit,
        text: out.join("\n") + "\n",
        errors,
    }
}
