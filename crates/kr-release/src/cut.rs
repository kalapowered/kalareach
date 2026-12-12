//! The kind of a release cut, and the bundled catalogue that kind compiles in.
//!
//! A release is cut for the tester channel or for the production channel. The kind is read from the
//! target and from the checkout's channel folder: a Windows target is a production release whatever
//! the folder says, and for any other target the checkout's `release/` folder holds one channel
//! folder with a `root.json`, which gives the kind. No variable and no secret sets it. The target
//! can make a cut the production kind, and never the tester kind.
//!
//! The kind selects the bundled catalogue in ONE place, [`Cut::bundle`]: a tester cut reads
//! `bundled-plugins-tester/` and its lock, a production cut reads `bundled-plugins/` and its lock.
//! Every reader of the bundled index and of its lock takes the [`Bundle`] it is given, and none
//! names a path of its own.

use std::path::Path;

use serde_json::Value;

use crate::refusal::{Refusal, Result, read_json, refuse, unreadable};

/// Where a checkout keeps its channels, one folder for each.
pub const CHANNELS: &str = "release";

/// The root a channel's folder holds.
pub const CHANNEL_ROOT_FILE: &str = "root.json";

/// The kind of a release cut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cut {
    /// A cut for the tester channel, which builds the controller with the tester catalogue root.
    Tester,
    /// A cut for the production channel, which holds no tester catalogue root.
    Production,
}

impl Cut {
    /// The kind of the cut that `checkout` makes for `target`.
    ///
    /// A Windows target is a production release. For every other target the checkout's `release/`
    /// folder holds exactly one channel folder, which is the tester channel's or the production
    /// channel's.
    ///
    /// # Errors
    ///
    /// For a target that is not a Windows one, returns a refusal when the checkout holds no channel
    /// folder, more than one, or one that is neither of the two.
    pub fn of(checkout: &Path, target: &str) -> Result<Self> {
        if target.contains("windows") {
            return Ok(Self::Production);
        }
        let found = channels(checkout)?;
        match found.as_slice() {
            [only] if *only == Self::Tester.channel() => Ok(Self::Tester),
            [only] if *only == Self::Production.channel() => Ok(Self::Production),
            [only] => refuse!(
                "{CHANNELS}/{only} is a channel folder that is neither {} nor {}",
                Self::Tester.channel(),
                Self::Production.channel()
            ),
            [] => refuse!(
                "the checkout's {CHANNELS}/ holds no channel folder with a {CHANNEL_ROOT_FILE}, \
                 so the kind of this cut is not known"
            ),
            many => refuse!(
                "the checkout's {CHANNELS}/ holds {} channel folders, and a cut is made from \
                 exactly one",
                many.len()
            ),
        }
    }

    /// What the kind is called where it is written down: in the release record and by the
    /// `cut` command.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Tester => "tester",
            Self::Production => "production",
        }
    }

    /// The name of this kind's channel folder under `release/`.
    #[must_use]
    pub const fn channel(self) -> &'static str {
        match self {
            Self::Tester => "tester-channel",
            Self::Production => "production-channel",
        }
    }

    /// The bundled catalogue this kind of cut compiles in: the one selection that every reader of
    /// the bundled index and of its lock follows.
    #[must_use]
    pub const fn bundle(self) -> Bundle {
        match self {
            Self::Tester => Bundle {
                lock: "bundled-plugins-tester.lock",
                index: "bundled-plugins-tester/targets/index.json",
                targets: "bundled-plugins-tester/metadata/targets.json",
                root: "bundled-plugins-tester/metadata/root.json",
                other_lock: "bundled-plugins.lock",
            },
            Self::Production => Bundle {
                lock: "bundled-plugins.lock",
                index: "bundled-plugins/targets/index.json",
                targets: "bundled-plugins/metadata/targets.json",
                root: "bundled-plugins/metadata/root.json",
                other_lock: "bundled-plugins-tester.lock",
            },
        }
    }

    /// The path a record cites, as this kind reads it. The records name the production bundle's
    /// lock, and a tester cut cites its own lock in that place.
    pub(crate) fn cited(self, path: &str) -> &str {
        if path == Self::Production.bundle().lock {
            self.bundle().lock
        } else {
            path
        }
    }
}

/// One bundled catalogue: the signed index a release reads its agent builds from, and what pins it.
#[derive(Clone, Copy, Debug)]
pub struct Bundle {
    /// The lock that names the plugins commit and pins the index and its targets metadata.
    pub lock: &'static str,
    /// The bundled index.
    pub index: &'static str,
    /// The bundled targets metadata, which pins the index.
    pub targets: &'static str,
    /// The bundled root. A tester build compiles in the root-role key identifiers of the tester
    /// bundle's root, and the guard reads the identifiers from that file.
    pub root: &'static str,
    /// The other bundle's lock, which names the same plugins commit where a checkout holds it.
    other_lock: &'static str,
}

impl Bundle {
    /// The lock of this bundle, read, after it is held to name the same plugins commit as the other
    /// bundle's lock where the checkout holds one: a checkout is made from one plugins revision.
    pub(crate) fn read_lock(&self, checkout: &Path) -> Result<Value> {
        let lock = read_json(&checkout.join(self.lock))?;
        let commit = commit_of(&lock, self.lock)?;
        let other = checkout.join(self.other_lock);
        if other.exists() && commit_of(&read_json(&other)?, self.other_lock)? != commit {
            refuse!(
                "{} and {} name different plugins commits, and a checkout is made from one",
                self.lock,
                self.other_lock
            );
        }
        Ok(lock)
    }

    /// The commit of the plugins repository this bundle was taken from.
    ///
    /// # Errors
    ///
    /// Returns a refusal when the lock cannot be read or names no commit, or when the other bundle's
    /// lock names another one.
    pub fn commit(&self, checkout: &Path) -> Result<String> {
        commit_of(&self.read_lock(checkout)?, self.lock)
    }
}

fn commit_of(lock: &Value, name: &str) -> Result<String> {
    lock["source"]["commit"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| Refusal(format!("{name} names no commit")))
}

/// The names of the channel folders of `checkout`: the folders of `release/` whose names end in
/// `-channel` and that hold a `root.json`, sorted.
pub(crate) fn channels(checkout: &Path) -> Result<Vec<String>> {
    let directory = checkout.join(CHANNELS);
    let entries = match std::fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(unreadable(&directory, &error)),
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| unreadable(&directory, &error))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with("-channel") && entry.path().join(CHANNEL_ROOT_FILE).is_file() {
            found.push(name);
        }
    }
    found.sort();
    Ok(found)
}
