//! The input `host-record`: the recorded frames of the fourth plugin host protocol, read as raw JSON
//! at both commits before any typed parser, so that a member the code does not know is a line and is
//! never lost.
//!
//! The file holds two sessions, `open` and `closed`, and the `descriptors`. A session holds its
//! `frames`, its `notices` and its `shape`. The input prints one line for each difference:
//!
//! * `<session>#<n>`: the frame at index `n` of a session. The digest covers the whole entry as the
//!   file has it: its connection, its bytes (or its length and digest) and its kind. A frame inserted
//!   before others moves each later frame to the next index, so each of them prints as changed;
//! * `<session>#shape` and `<session>#notices`: the shape of a session and its set of notices, each
//!   as one value;
//! * `descriptors#<name>`: a descriptor, by name.
//!
//! These lines have the kind `added`, `removed` or `changed`; a side that lacks the value reads as
//! `null`, and the kind says which side lacks it. A member the census does not know, at the top level
//! or in a session, is a line of kind `member`. Its key is its location, `/<name>` or
//! `/<session>/<name>`, with each name written as a part of a location as the input `lock` writes it,
//! and its digest keeps an absent member apart from a `null`.
//!
//! A record that lacks a session, `descriptors`, or the `frames` of a session is not the record that
//! has it empty: the census prints a line of kind `member` keyed `/<session>`, `/<session>/frames` or
//! `/descriptors` whichever side has it, each side as `{"present": false}` or `{"present": true}`. A
//! `notices` or a `shape` that a record lacks reads as `null`, so that its line prints as added or
//! removed. The census exits 2 for a record that is no JSON, whose top level is no object, whose
//! sessions or descriptors are no object, or whose frames or notices are no list, at the head also
//! where the base lacks the file.
//!
//! The first level that has the file is 0.79: for a base below it that lacks the file, the input
//! prints one line of kind `absent` and none of the head's lines (see the module `census`).

use std::collections::{BTreeMap, BTreeSet};

use kr_protocol::retained::FIRST_HOST_4_LEVEL;
use kr_protocol::update::CompatibilityLevel;
use serde_json::{Map, Value, json};

use super::lock::{part, presence};
use super::{CensusKind, CensusLine, Commits, Group, ReadInput, Sides, change_kind};

/// The input's name in the output.
const NAME: &str = "host-record";

/// Where a commit keeps the recorded frames.
const RECORD_PATH: &str = "crates/kr-plugin-service/tests/recorded/host-4-frames.json";

/// The first level that has the file: a base below it need not.
const HISTORICAL_FROM: CompatibilityLevel = FIRST_HOST_4_LEVEL;

/// The sessions of the record, in the order of the output.
const SESSIONS: [&str; 2] = ["open", "closed"];

/// The members of a session that print as lines of their own.
const SESSION_MEMBERS: [&str; 3] = ["frames", "notices", "shape"];

/// What one session holds. A session that the record lacks is the default: nothing is there, and
/// that is kept apart from a session that is there and holds nothing.
#[derive(Default)]
struct Session {
    /// Whether the record has the session.
    present: bool,
    /// Whether the session has `frames`, which may be an empty list.
    has_frames: bool,
    frames: Vec<Value>,
    notices: Option<Value>,
    shape: Option<Value>,
    /// The members the census does not know, by location.
    unknown: BTreeMap<String, Value>,
}

/// What one commit's record holds.
struct Record {
    sessions: [Session; 2],
    /// Whether the record has `descriptors`, which may be an empty object.
    has_descriptors: bool,
    descriptors: BTreeMap<String, Value>,
    /// The members of the top level the census does not know, by location.
    unknown: BTreeMap<String, Value>,
}

/// The members of `map` that are not in `known`, by their location under `place`. A name is written
/// as a part of a location, so that two places never give one text.
fn unknown_members(
    place: &str,
    map: &Map<String, Value>,
    known: &[&str],
) -> BTreeMap<String, Value> {
    map.iter()
        .filter(|(name, _)| !known.contains(&name.as_str()))
        .map(|(name, value)| (format!("{place}/{}", part(name)), value.clone()))
        .collect()
}

/// The member of `map` called `name`, which has to be an object where it is there.
fn container<'a>(
    map: &'a Map<String, Value>,
    name: &str,
    what: &str,
) -> Result<Option<&'a Map<String, Value>>, String> {
    map.get(name)
        .map(|value| {
            value
                .as_object()
                .ok_or_else(|| format!("{what} is not an object"))
        })
        .transpose()
}

/// The member of `session` called `name`, which has to be a list where it is there.
fn list<'a>(
    session: &'a Map<String, Value>,
    name: &str,
    what: &str,
) -> Result<Option<&'a Vec<Value>>, String> {
    session
        .get(name)
        .map(|value| {
            value
                .as_array()
                .ok_or_else(|| format!("{name} of {what} is not a list"))
        })
        .transpose()
}

impl Session {
    fn read(name: &str, map: &Map<String, Value>, side: &str) -> Result<Self, String> {
        let what = format!("the session {name} of the recorded frames at the {side}");
        let frames = list(map, "frames", &what)?;
        let notices = list(map, "notices", &what)?.map(|notices| Value::Array(notices.clone()));
        Ok(Self {
            present: true,
            has_frames: frames.is_some(),
            frames: frames.cloned().unwrap_or_default(),
            notices,
            shape: map.get("shape").cloned(),
            unknown: unknown_members(&format!("/{name}"), map, &SESSION_MEMBERS),
        })
    }
}

impl Record {
    /// The record in `text`, held to the containers the lines need: it is JSON, its top level, its
    /// sessions and its descriptors are objects, and the frames and the notices of a session are
    /// lists. A member that is not there reads as absent.
    fn read(text: &str, side: &str) -> Result<Self, String> {
        let record: Value = serde_json::from_str(text)
            .map_err(|error| format!("{RECORD_PATH} at the {side} is not JSON: {error}"))?;
        let top = record
            .as_object()
            .ok_or_else(|| format!("{RECORD_PATH} at the {side} is not an object"))?;
        let what = format!("the descriptors of the recorded frames at the {side}");
        let descriptors = container(top, "descriptors", &what)?;
        let mut sessions = [Session::default(), Session::default()];
        for (session, name) in sessions.iter_mut().zip(SESSIONS) {
            let what = format!("the session {name} of the recorded frames at the {side}");
            if let Some(map) = container(top, name, &what)? {
                *session = Session::read(name, map, side)?;
            }
        }
        Ok(Self {
            sessions,
            has_descriptors: descriptors.is_some(),
            descriptors: descriptors
                .map(|descriptors| {
                    descriptors
                        .iter()
                        .map(|(name, value)| (name.clone(), value.clone()))
                        .collect()
                })
                .unwrap_or_default(),
            unknown: unknown_members("", top, &["open", "closed", "descriptors"]),
        })
    }
}

/// The line for the difference between `before` and `after` at `key`, when there is one. An absent
/// side reads as `null`, and the kind says which side lacks the value.
fn line(key: String, before: Option<&Value>, after: Option<&Value>) -> Option<CensusLine> {
    change_kind(Group::Plain, before, after)
        .map(|kind| CensusLine::new(NAME, key, kind, before, after))
}

/// A line for each member that one side lacks or the two have differently, the value of each side
/// entering the digest with its presence kept apart from `null`.
fn member_lines(old: &BTreeMap<String, Value>, new: &BTreeMap<String, Value>) -> Vec<CensusLine> {
    let locations: BTreeSet<&String> = old.keys().chain(new.keys()).collect();
    let mut lines = Vec::new();
    for location in locations {
        let (before, after) = (old.get(location), new.get(location));
        if before != after {
            lines.push(CensusLine::new(
                NAME,
                location.clone(),
                CensusKind::Member,
                Some(&presence(before)),
                Some(&presence(after)),
            ));
        }
    }
    lines
}

/// A line of kind `member` for a container that one side has and the other lacks, whatever it holds:
/// an empty container and a missing one are two records.
fn container_line(location: String, before: bool, after: bool) -> Option<CensusLine> {
    (before != after).then(|| {
        CensusLine::new(
            NAME,
            location,
            CensusKind::Member,
            Some(&json!({ "present": before })),
            Some(&json!({ "present": after })),
        )
    })
}

fn session_lines(name: &str, old: &Session, new: &Session) -> Vec<CensusLine> {
    let mut lines = Vec::new();
    lines.extend(container_line(format!("/{name}"), old.present, new.present));
    lines.extend(container_line(
        format!("/{name}/frames"),
        old.has_frames,
        new.has_frames,
    ));
    for n in 0..old.frames.len().max(new.frames.len()) {
        let (before, after) = (old.frames.get(n), new.frames.get(n));
        lines.extend(line(format!("{name}#{n}"), before, after));
    }
    let (before, after) = (old.shape.as_ref(), new.shape.as_ref());
    lines.extend(line(format!("{name}#shape"), before, after));
    let (before, after) = (old.notices.as_ref(), new.notices.as_ref());
    lines.extend(line(format!("{name}#notices"), before, after));
    lines.extend(member_lines(&old.unknown, &new.unknown));
    lines
}

fn descriptor_lines(
    old: &BTreeMap<String, Value>,
    new: &BTreeMap<String, Value>,
) -> Vec<CensusLine> {
    let names: BTreeSet<&String> = old.keys().chain(new.keys()).collect();
    let mut lines = Vec::new();
    for name in names {
        lines.extend(line(
            format!("descriptors#{name}"),
            old.get(name),
            new.get(name),
        ));
    }
    lines
}

/// A line for each difference between two records.
fn record_lines(old: &Record, new: &Record) -> Vec<CensusLine> {
    let mut lines = Vec::new();
    for ((name, old), new) in SESSIONS.iter().zip(&old.sessions).zip(&new.sessions) {
        lines.extend(session_lines(name, old, new));
    }
    lines.extend(container_line(
        "/descriptors".to_owned(),
        old.has_descriptors,
        new.has_descriptors,
    ));
    lines.extend(descriptor_lines(&old.descriptors, &new.descriptors));
    lines.extend(member_lines(&old.unknown, &new.unknown));
    lines
}

impl Commits<'_> {
    pub(super) fn host_record(&self, base_level: CompatibilityLevel) -> Result<ReadInput, String> {
        match self.both_from(RECORD_PATH, HISTORICAL_FROM, base_level)? {
            Sides::HeadOnly(new) => {
                Record::read(&new, "head")?;
                Ok(self.head_only(NAME, RECORD_PATH))
            }
            Sides::Both(old, new) => {
                let (old_record, new_record) =
                    (Record::read(&old, "base")?, Record::read(&new, "head")?);
                Ok(ReadInput {
                    detail: self.detail(RECORD_PATH, &old, &new),
                    lines: record_lines(&old_record, &new_record),
                    comments: Vec::new(),
                    headers: Vec::new(),
                })
            }
        }
    }
}
