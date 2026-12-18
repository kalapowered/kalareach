//! Preferences read through macOS's `defaults`.
//!
//! A domain is either a preference domain's name or the absolute path of a preferences file, which
//! `defaults` takes in its place; a test addresses a file of its own that way, because the person's
//! own domains are not reachable from a scratch home.

use std::ffi::OsStr;

use super::tool::{self, Call, DEFAULTS, Ended, PLUTIL};

/// Sets one string preference.
///
/// # Errors
///
/// Returns why the write did not happen: a tool that is not there, did not answer in time or
/// refused.
pub(super) fn write_string(domain: &str, key: &str, value: &str) -> std::io::Result<()> {
    changed(&["write", domain, key, "-string", value])
}

/// Deletes one preference. A key that is not there is as it should be.
///
/// # Errors
///
/// Returns why the delete did not happen: a tool that is not there or did not answer in time.
pub(super) fn delete_key(domain: &str, key: &str) -> std::io::Result<()> {
    match tool::run(&Call {
        program: OsStr::new(DEFAULTS),
        environment: &[],
        arguments: &["delete", domain, key],
        input: b"",
    }) {
        // `defaults` says there is no such key with a status of its own; the read back that the
        // caller makes tells a key that is gone from one that is kept.
        Ended::Finished { .. } => Ok(()),
        Ended::NotStarted(kind) => Err(kind.into()),
        Ended::Unanswered => Err(std::io::ErrorKind::TimedOut.into()),
    }
}

/// Runs `defaults` with `arguments`, which must end with status 0.
fn changed(arguments: &[&str]) -> std::io::Result<()> {
    match tool::run(&Call {
        program: OsStr::new(DEFAULTS),
        environment: &[],
        arguments,
        input: b"",
    }) {
        Ended::Finished { code: Some(0), .. } => Ok(()),
        Ended::Finished { .. } => Err(std::io::Error::other("defaults did not write")),
        Ended::NotStarted(kind) => Err(kind.into()),
        Ended::Unanswered => Err(std::io::ErrorKind::TimedOut.into()),
    }
}

/// One preference as JSON: `Ok(None)` where the domain or the key is not there.
///
/// # Errors
///
/// Returns why the preference could not be read, as [`read_string`] does, and where what it holds
/// is not JSON.
pub(super) fn read_json(domain: &str, key: &str) -> std::io::Result<Option<serde_json::Value>> {
    let exported = match tool::run(&Call {
        program: OsStr::new(DEFAULTS),
        environment: &[],
        arguments: &["export", domain, "-"],
        input: b"",
    }) {
        Ended::Finished {
            code: Some(0),
            printed,
        } => printed,
        Ended::Finished { .. } => {
            return Err(std::io::Error::other("defaults did not export the domain"));
        }
        Ended::NotStarted(std::io::ErrorKind::NotFound) => return Ok(None),
        Ended::NotStarted(kind) => return Err(kind.into()),
        Ended::Unanswered => return Err(std::io::ErrorKind::TimedOut.into()),
    };
    match tool::run(&Call {
        program: OsStr::new(PLUTIL),
        environment: &[],
        arguments: &["-extract", key, "json", "-o", "-", "-"],
        input: &exported,
    }) {
        Ended::Finished {
            code: Some(0),
            printed,
        } => serde_json::from_slice(&printed)
            .map(Some)
            .map_err(std::io::Error::other),
        Ended::Finished { code: Some(1), .. } => Ok(None),
        Ended::Finished { .. } => Err(std::io::Error::other("plutil did not answer")),
        Ended::NotStarted(kind) => Err(kind.into()),
        Ended::Unanswered => Err(std::io::ErrorKind::TimedOut.into()),
    }
}

/// One string preference: `Ok(None)` where the domain or the key is not there, or where there is no
/// `defaults` to ask (a platform that is not macOS has no such preferences), and an error where a
/// program that is there did not answer in time or at all, which is not an answer.
///
/// # Errors
///
/// Returns why the preference could not be read.
pub(super) fn read_string(domain: &str, key: &str) -> std::io::Result<Option<String>> {
    let exported = match tool::run(&Call {
        program: OsStr::new(DEFAULTS),
        environment: &[],
        arguments: &["export", domain, "-"],
        input: b"",
    }) {
        Ended::Finished {
            code: Some(0),
            printed,
        } => printed,
        Ended::Finished { .. } => {
            return Err(std::io::Error::other("defaults did not export the domain"));
        }
        Ended::NotStarted(std::io::ErrorKind::NotFound) => return Ok(None),
        Ended::NotStarted(kind) => return Err(kind.into()),
        Ended::Unanswered => return Err(std::io::ErrorKind::TimedOut.into()),
    };
    match tool::run(&Call {
        program: OsStr::new(PLUTIL),
        environment: &[],
        arguments: &["-extract", key, "raw", "-o", "-", "-"],
        input: &exported,
    }) {
        Ended::Finished {
            code: Some(0),
            printed,
        } => Ok(Some(raw_value(&printed))),
        // `plutil` says there is no such key with this status and no other.
        Ended::Finished { code: Some(1), .. } => Ok(None),
        Ended::Finished { .. } => Err(std::io::Error::other("plutil did not answer")),
        Ended::NotStarted(kind) => Err(kind.into()),
        Ended::Unanswered => Err(std::io::ErrorKind::TimedOut.into()),
    }
}

/// The value that `plutil -extract ... raw` printed: the text before the one newline that ends it,
/// with any spaces at its ends as they are, so that a profile name is put back as it was.
fn raw_value(printed: &[u8]) -> String {
    let text = String::from_utf8_lossy(printed);
    text.strip_suffix('\n').unwrap_or(text.as_ref()).to_owned()
}

#[cfg(test)]
mod tests {
    use super::raw_value;

    /// A name with a space at either end comes back with it: the restore writes that name, not
    /// another one.
    #[test]
    fn a_value_keeps_the_spaces_at_its_ends_and_loses_only_the_newline() {
        assert_eq!(raw_value(b" Pro \n"), " Pro ");
        assert_eq!(raw_value(b"Pro\n"), "Pro");
        assert_eq!(raw_value(b"Pro"), "Pro");
        assert_eq!(raw_value(b"\n"), "");
    }
}
