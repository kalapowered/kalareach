//! The directory a root shell is to start in, and the words for one that cannot be used.
//!
//! A start in a directory that does not open fails, whatever the platform and the reason, and the
//! person is told which of them it is in the same words: the name is not there, is not a
//! directory, may not be entered, or cannot be opened for another reason. On Windows the system
//! looks at the directory only as it creates the process, so the same words tell a name that is not
//! there, is not a directory or holds a NUL character; a directory that is there and cannot be
//! entered fails the creation in the system's own words. A name that no directory can have is
//! refused by itself, before the system is asked about it: a system call reads a name up to its
//! first NUL character, so a name with one in it would be read as the shorter name in front of it.

/// What every refusal of a start directory begins with.
const START_PLACE: &str = "the place the session was to start in";

/// What a refused start says when the folder it was to start in is not the one the host placed
/// the session by.
pub(super) const CHANGED: &str =
    "the place the session was to start in changed while the session started";

/// What a refused start says when the identity of the folder it was to start in, or of the folders
/// above it, could not be read.
pub(super) const UNREADABLE: &str =
    "the place the session was to start in could not be read while the session started";

/// The error of a start directory that did not open, with words that name what is wrong with it.
pub(super) fn why_it_does_not_open(error: std::io::Error) -> std::io::Error {
    let words = match error.kind() {
        std::io::ErrorKind::NotFound => format!("{START_PLACE} is not there"),
        std::io::ErrorKind::NotADirectory => format!("{START_PLACE} is not a directory"),
        std::io::ErrorKind::PermissionDenied => format!("{START_PLACE} may not be entered"),
        _ => format!("{START_PLACE} cannot be opened: {error}"),
    };
    std::io::Error::new(error.kind(), words)
}

/// Refuses a start directory whose name holds a NUL character.
///
/// # Errors
///
/// Returns the refusal, in the words of a directory that cannot be opened.
pub(super) fn refuse_a_name_with_a_nul(named: &str) -> std::io::Result<()> {
    if named.contains('\0') {
        return Err(why_it_does_not_open(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "its name holds a NUL character",
        )));
    }
    Ok(())
}

/// Looks at the directory `named` names, for a platform whose system looks at it only as it
/// creates the process: the start is refused here, with the words of the refusal that a directory
/// that does not open meets everywhere, and the system is not asked to create a process in it.
///
/// # Errors
///
/// Returns the refusal when the name holds a NUL character, is not there, is not a directory or
/// cannot be looked at.
#[cfg(any(windows, test))]
pub(super) fn look_at(named: &str) -> std::io::Result<()> {
    refuse_a_name_with_a_nul(named)?;
    match std::fs::metadata(named) {
        Ok(found) if found.is_dir() => Ok(()),
        Ok(_) => Err(why_it_does_not_open(std::io::Error::from(
            std::io::ErrorKind::NotADirectory,
        ))),
        Err(error) => Err(why_it_does_not_open(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A name that holds a NUL character is refused with the words of a directory that does not
    /// open, on every platform, whatever stands in front of the NUL: a directory that is there
    /// would otherwise be the one a system call reads.
    #[test]
    fn a_name_with_a_nul_in_it_is_refused_in_the_words_of_a_directory_that_does_not_open() {
        let host = kr_ipc::testing::TempHost::create();
        let there = host.root().display().to_string();
        for (what, named) in [
            (
                "a directory that is there, then a NUL",
                format!("{there}\0"),
            ),
            (
                "a directory that is there, a NUL, then a name that is not",
                format!("{there}\0missing"),
            ),
            ("a NUL alone", "\0".to_owned()),
        ] {
            let refusal = refuse_a_name_with_a_nul(&named).expect_err(what);
            assert_eq!(refusal.kind(), std::io::ErrorKind::InvalidInput, "{what}");
            assert_eq!(
                refusal.to_string(),
                "the place the session was to start in cannot be opened: its name holds a NUL \
                 character",
                "{what}"
            );
            let looked_at = look_at(&named).expect_err(what);
            assert_eq!(looked_at.to_string(), refusal.to_string(), "{what}");
        }
        refuse_a_name_with_a_nul(&there).expect("a name without one is not refused here");
    }

    /// The look at a directory that does not open names what is wrong with it, and one that is
    /// there passes.
    #[test]
    fn the_look_at_a_directory_gives_the_words_of_what_is_wrong_with_it() {
        let host = kr_ipc::testing::TempHost::create();
        let file = host.root().join("a-file");
        std::fs::write(&file, b"a file\n").expect("a file");
        let words = |named: &std::path::Path| {
            look_at(&named.display().to_string())
                .err()
                .map(|refusal| refusal.to_string())
        };
        assert_eq!(
            words(&host.root().join("not-there")).as_deref(),
            Some("the place the session was to start in is not there"),
            "a name that is not there"
        );
        assert_eq!(
            words(&file).as_deref(),
            Some("the place the session was to start in is not a directory"),
            "a name that is a file"
        );
        assert_eq!(words(host.root()), None, "a directory that is there passes");
    }
}
