//! Where a restore tries to start a session, in what order, and the one sentence it says when it
//! starts somewhere else.
//!
//! Both are pure: the list's engine gives the facts and takes the answer.
//!
//! **The order.** The folder the session's shell was last read in (the entry's last folder), then
//! the folder the session started in, then the home folder. Each saved folder goes through the
//! five-answer check of [`super::Restore::check`]; only "the same" starts there, and every other
//! answer goes on to the next. The home folder is not saved and has no identity to check: the one
//! rule that names it is the caller's, given to [`candidates`] as an input, because the worker
//! reads it from the shell's own environment first, then from the account database, then falls
//! back to the root folder, and the host's own environment can lack it. A host that has no home
//! folder to give gets two candidates at most.
//!
//! **What the engine does with them.** [`Asked`](super::Asked) holds one folder, so the engine asks
//! one candidate at a time, in order, and stops at the first the check answers "the same" (see
//! [`start_at`]); a start that the worker refuses as changed counts as "gone" and the engine goes
//! on to the next candidate. A mark clears the last folder, so the engine takes the parts of the
//! sentence (the folder started in and the folder wanted) before it marks the entry.
//!
//! **The sentence.** Only where a session started somewhere other than the first candidate, and
//! whatever the reason: "Started in `proj`, not `src`." It names the two folders by their last
//! component and nothing else of them, never a path, a volume or a number. The home folder is
//! "the home folder" and the root folder "the root folder", so the account's name is never said.
//! Where the two last components are equal, each is given with the components above it until the
//! two differ ("Started in `a/src`, not `b/src`."). A component longer than [`NAME_LIMIT`]
//! characters is cut there and ends in an ellipsis; where the cut makes the two names equal after
//! all, the sentence says "Started in another folder of the same name."

use super::folder::Answer;
use super::record::{self, Entry, Folder};

/// The most characters of one component of a folder's name that the sentence shows.
pub const NAME_LIMIT: usize = 40;

/// A place a restore may start a session in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Candidate {
    /// The folder the session's root shell was last read in.
    Last(Folder),
    /// The folder the session started in.
    Start(Folder),
    /// The home folder, as the caller's rule names it. It is not saved, so no identity is checked.
    Home(String),
}

impl Candidate {
    /// The path of the candidate.
    #[must_use]
    pub fn path(&self) -> &str {
        match self {
            Self::Last(folder) | Self::Start(folder) => &folder.path,
            Self::Home(path) => path,
        }
    }

    /// The saved folder to check, where the candidate is a saved one.
    #[must_use]
    pub const fn saved(&self) -> Option<&Folder> {
        match self {
            Self::Last(folder) | Self::Start(folder) => Some(folder),
            Self::Home(_) => None,
        }
    }
}

/// The places to try for an entry, in order: its last folder, its start folder, then `home`, the
/// home folder by the caller's one rule, where there is one. An entry written before last folders
/// existed has none, so it restores from its start folder. The home folder is left out where it is
/// not a path the list keeps, and where an earlier candidate is that very folder.
#[must_use]
pub fn candidates(entry: &Entry, home: Option<&str>) -> Vec<Candidate> {
    let mut found = Vec::new();
    if let Some(last) = &entry.last_folder {
        found.push(Candidate::Last(last.clone()));
    }
    if let Some(start) = &entry.folder {
        found.push(Candidate::Start(start.clone()));
    }
    if let Some(home) = home.filter(|home| record::path_is_kept(home))
        && found.iter().all(|candidate| candidate.path() != home)
    {
        found.push(Candidate::Home(home.to_owned()));
    }
    found
}

/// The first candidate that a session may start in: the first saved one whose check answers "the
/// same" (`answer_of` is asked for each saved folder in order and for none after the one that
/// answers so), or the home folder, which has nothing to check. Nothing where no candidate is
/// left.
#[must_use]
pub fn start_at(
    candidates: &[Candidate],
    mut answer_of: impl FnMut(&Folder) -> Answer,
) -> Option<&Candidate> {
    candidates.iter().find(|candidate| {
        candidate
            .saved()
            .is_none_or(|folder| answer_of(folder) == Answer::Same)
    })
}

/// What a folder is called in the sentence.
enum Name<'a> {
    Home,
    Root,
    Folder(Vec<&'a str>),
}

impl<'a> Name<'a> {
    fn of(path: &'a str, home: Option<&str>) -> Self {
        let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
        if Some(path) == home {
            Self::Home
        } else if parts.is_empty() {
            Self::Root
        } else {
            Self::Folder(parts)
        }
    }

    /// The name with the last `count` components of a folder (all of them where it has fewer).
    fn shown(&self, count: usize) -> String {
        match self {
            Self::Home => "the home folder".to_owned(),
            Self::Root => "the root folder".to_owned(),
            Self::Folder(parts) => {
                let from = parts.len().saturating_sub(count);
                let text: Vec<String> = parts[from..].iter().map(|part| limited(part)).collect();
                format!("`{}`", text.join("/"))
            }
        }
    }

    /// How many components the name can show.
    fn depth(&self) -> usize {
        match self {
            Self::Home | Self::Root => 1,
            Self::Folder(parts) => parts.len(),
        }
    }
}

/// A component as the sentence shows it: cut at [`NAME_LIMIT`] characters, with an ellipsis.
fn limited(part: &str) -> String {
    if part.chars().count() > NAME_LIMIT {
        let cut: String = part.chars().take(NAME_LIMIT).collect();
        format!("{cut}…")
    } else {
        part.to_owned()
    }
}

/// The sentence for a session that started in `started_in` where `wanted` was the first place to
/// try, or nothing where it started there. It says no reason. `home` is the home folder by the
/// caller's rule, which the sentence calls "the home folder".
#[must_use]
pub fn sentence(started_in: &str, wanted: &str, home: Option<&str>) -> Option<String> {
    if started_in == wanted {
        return None;
    }
    let (started, aimed) = (Name::of(started_in, home), Name::of(wanted, home));
    for count in 1..=started.depth().max(aimed.depth()) {
        let (left, right) = (started.shown(count), aimed.shown(count));
        if left != right {
            return Some(format!("Started in {left}, not {right}."));
        }
    }
    Some("Started in another folder of the same name.".to_owned())
}
