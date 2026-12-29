// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What to call a menu of Codex's that no request of its server explains: the update offer, folder
//! trust, sign-in and the like. The phone shows that piece of the screen with its keys.

/// Words on the screen, and what to call it.
const KNOWN: [(&str, &str); 9] = [
    // Not its title, which a note in the conversation repeats.
    ("Skip until next version", "Codex offers an update."),
    ("Trust this folder?", "Codex asks whether you trust this folder."),
    ("Sign in with", "Codex needs you to sign in."),
    ("Hooks need review", "Codex asks you to look at new hooks."),
    ("Lifecycle hooks from config", "Codex shows its hooks."),
    ("Approaching rate limits", "Codex says that you are near your usage limit."),
    ("reached your workspace", "Codex says that your workspace reached its limit."),
    ("Resume a previous session", "Codex shows its list of conversations."),
    ("is no longer available", "Codex says that your model is gone."),
];

/// Pages that the person opened at the desk to read: the transcript and the changes.
const READING: [&str; 2] = ["T R A N S C R I P T", "D I F F"];

pub fn name(rows: &[String]) -> Option<&'static str> {
    let shows = |words: &str| rows.iter().any(|row| row.contains(words));
    if rows.iter().all(|row| row.trim().is_empty()) || READING.into_iter().any(&shows) {
        return None;
    }
    let known = KNOWN.iter().find(|(words, _)| shows(words));
    Some(known.map_or("Codex waits for you.", |(_, called)| called))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_what_it_knows() {
        let rows = |text: &str| text.lines().map(str::to_owned).collect::<Vec<_>>();
        let update =
            rows("  Update available · 1 → 2\n› 1. Update now\n  3. Skip until next version");
        assert_eq!(name(&update), Some("Codex offers an update."));
        assert_eq!(name(&rows("› 1. Something new\n")), Some("Codex waits for you."));
        let later = rows("Update available! 1 -> 2\n› 1. Something new\n");
        assert_eq!(name(&later), Some("Codex waits for you."));
        assert_eq!(name(&rows("/ T R A N S C R I P T /\nhello")), None);
        assert_eq!(name(&rows("\n\n")), None);
    }
}
