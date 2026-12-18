//! Preferences read through macOS's `defaults`.
//!
//! A domain is either a preference domain's name or the absolute path of a preferences file, which
//! `defaults` takes in its place; a test addresses a file of its own that way, because the person's
//! own domains are not reachable from a scratch home.

use std::ffi::OsStr;

use super::tool::{self, Call, DEFAULTS, Ended, PLUTIL};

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
        } => Ok(Some(String::from_utf8_lossy(&printed).trim().to_owned())),
        // `plutil` says there is no such key with this status and no other.
        Ended::Finished { code: Some(1), .. } => Ok(None),
        Ended::Finished { .. } => Err(std::io::Error::other("plutil did not answer")),
        Ended::NotStarted(kind) => Err(kind.into()),
        Ended::Unanswered => Err(std::io::ErrorKind::TimedOut.into()),
    }
}
