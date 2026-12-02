//! The input `host-record`: the recorded frames of the fourth plugin host protocol, read as raw JSON
//! at both commits.

use serde_json::{Map, Value};

use super::{Commits, ReadInput, Sides};
use kr_protocol::retained::FIRST_HOST_4_LEVEL;
use kr_protocol::update::CompatibilityLevel;

/// The input's name in the output.
const NAME: &str = "host-record";

/// Where a commit keeps the recorded frames.
const RECORD_PATH: &str = "crates/kr-plugin-service/tests/recorded/host-4-frames.json";

/// The first level that has the file: a base below it need not.
const HISTORICAL_FROM: CompatibilityLevel = FIRST_HOST_4_LEVEL;

/// The member of the top level that holds `name`, which has to be an object where it is there.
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

/// Holds the record in `text` to the containers the lines need: it is JSON, its top level, its
/// sessions and its descriptors are objects, and the frames and the notices of a session are lists.
fn check(text: &str, side: &str) -> Result<(), String> {
    let record: Value = serde_json::from_str(text)
        .map_err(|error| format!("{RECORD_PATH} at the {side} is not JSON: {error}"))?;
    let top = record
        .as_object()
        .ok_or_else(|| format!("{RECORD_PATH} at the {side} is not an object"))?;
    container(top, "descriptors", "the descriptors of the recorded frames")?;
    for name in ["open", "closed"] {
        let what = format!("the session {name} of the recorded frames");
        let Some(session) = container(top, name, &what)? else {
            continue;
        };
        for member in ["frames", "notices"] {
            if session.get(member).is_some_and(|value| !value.is_array()) {
                return Err(format!("{member} of {what} is not a list"));
            }
        }
    }
    Ok(())
}

impl Commits<'_> {
    pub(super) fn host_record(&self, base_level: CompatibilityLevel) -> Result<ReadInput, String> {
        match self.both_from(RECORD_PATH, HISTORICAL_FROM, base_level)? {
            Sides::HeadOnly(new) => {
                check(&new, "head")?;
                Ok(self.head_only(NAME, RECORD_PATH))
            }
            Sides::Both(old, new) => {
                check(&old, "base")?;
                check(&new, "head")?;
                Ok(ReadInput {
                    detail: self.detail(RECORD_PATH, &old, &new),
                    lines: Vec::new(),
                    comments: Vec::new(),
                    headers: Vec::new(),
                })
            }
        }
    }
}
