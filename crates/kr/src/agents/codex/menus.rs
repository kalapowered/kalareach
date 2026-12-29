// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What to call a menu of Codex's that no request of its server explains: the update offer, folder
//! trust, sign-in and the like, and where its dialog begins. The phone shows that piece of the screen
//! with its keys.

/// The one menu of Codex's where a number only marks a yes, which Enter alone gives, so that no
/// stray reply of a terminal can.
pub const TRUST: &str = "Codex asks whether you trust this folder.";

/// Words on the screen, and what to call it.
const KNOWN: [(&str, &str); 9] = [
    // Not its title, which a note in the conversation repeats.
    ("Skip until next version", "Codex offers an update."),
    ("Trust this folder?", TRUST),
    ("Sign in with", "Codex needs you to sign in."),
    ("Hooks need review", "Codex asks you to look at new hooks."),
    ("Lifecycle hooks from config", "Codex shows its hooks."),
    ("Approaching rate limits", "Codex says that you are near your usage limit."),
    ("reached your workspace", "Codex says that your workspace reached its limit."),
    ("Resume a previous session", "Codex shows its list of conversations."),
    ("is no longer available", "Codex says that your model is gone."),
];

/// Titles of the dialogs that Codex opens below a conversation, whole and as they begin. Where one
/// of them stands, it is sure where a dialog begins.
const TITLES: [&str; 22] = [
    "Select Model",
    "Select Model and Effort",
    "Select Approval Mode",
    "Select a review preset",
    "Select a base branch",
    "Select a commit to review",
    "Select Syntax Theme",
    "Update Model Permissions",
    "Enable full access?",
    "Approaching rate limits",
    "Implement this plan?",
    "Use this reset?",
    "Usage limit resets",
    "Skills",
    "Hooks",
    "Apps",
    "Plugins",
    "Subagents",
    "Experimental features",
    "Configure Status Line",
    "Archive this session?",
    "Delete this session?",
];
const BEGINNINGS: [&str; 3] =
    ["Would you like to ", "Do you want to approve ", "Select Reasoning Level for "];
/// A form, and a question: "Field 1/2", "Question 1/1".
const NUMBERED: [&str; 2] = ["Field ", "Question "];

/// The row of the dialog's title. Codex writes it two columns in, below two empty rows or at the top
/// of the screen. The first such row, so that nothing below a dialog's own title can cut it.
fn title(rows: &[String]) -> Option<usize> {
    rows.iter().enumerate().position(|(at, row)| {
        let Some(row) = row.strip_prefix("  ").map(str::trim_end) else { return false };
        let numbered = |word: &&str| {
            let rest = row.strip_prefix(word);
            rest.is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
        };
        rows[..at].iter().rev().take(2).all(|above| above.trim().is_empty())
            && (TITLES.contains(&row)
                || BEGINNINGS.iter().any(|words| row.starts_with(words))
                || NUMBERED.iter().any(numbered))
    })
}

/// What a card shows of the screen: the dialog where it is sure where that begins, and else all.
pub fn dialog(rows: &[String]) -> &[String] {
    &rows[title(rows).unwrap_or(0)..]
}

/// Whether the top of what waits is on the screen. It is below an empty row, under a title that we
/// know, or below the conversation, whose rows alone start in the first column. A dialog that fills
/// the screen has none of these, and may have lost its top.
pub fn top_in_view(rows: &[String]) -> bool {
    // A dialog marks the chosen line and says that there is more there.
    let above = |row: &String| row.starts_with(|c: char| !c.is_whitespace() && !"›↑↓".contains(c));
    rows.first().is_none_or(|row| row.trim().is_empty())
        || title(rows).is_some()
        || rows.iter().any(above)
}

/// Pages that the person opened at the desk to read: the transcript and the changes.
const READING: [&str; 2] = ["T R A N S C R I P T", "D I F F"];

pub fn name(rows: &[String]) -> Option<&'static str> {
    let shows = |words: &str| rows.iter().any(|row| row.contains(words));
    if rows.iter().all(|row| row.trim().is_empty()) || READING.into_iter().any(&shows) {
        return None;
    }
    let known = KNOWN.iter().find(|(words, _)| shows(words));
    Some(known.map_or("", |(_, called)| called))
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
        assert_eq!(name(&rows("› 1. Something new\n")), Some(""));
        let later = rows("Update available! 1 -> 2\n› 1. Something new\n");
        assert_eq!(name(&later), Some(""));
        assert_eq!(name(&rows("/ T R A N S C R I P T /\nhello")), None);
        assert_eq!(name(&rows("\n\n")), None);
    }

    fn rows(text: &str) -> Vec<String> {
        text.lines().map(str::to_owned).collect()
    }

    #[test]
    fn cuts_only_where_a_dialog_surely_begins() {
        // As Codex 0.179 and 0.180 ask before an MCP tool, under what was said.
        let screen = rows(
            "• I'll delete them.\n\n    ▸ Calling records.delete_records\n\n\n  Field 1/1\n  \
             Allow the records MCP server to run tool \"delete_records\"?\n\n  ids: [1]\n\n  \
             › 1. Allow\n    4. Cancel\n  enter to submit | esc to cancel",
        );
        assert_eq!(dialog(&screen)[0], "  Field 1/1");
        assert!(top_in_view(&screen));
        // A picker has empty rows under its title too, and what it asks stays with it. A form's
        // words can't cut it: its own title comes first.
        let picker =
            rows("• Done.\n\n\n  Select Model and Effort\n\n\n  1. GPT\n› 2. Luna\n↓\n  esc back");
        assert_eq!(dialog(&picker)[0], "  Select Model and Effort");
        let tricked = rows("\n  Field 1/2\n  Delete all?\n\n\n  Field 1/1\n  Say hello?");
        assert_eq!(dialog(&tricked)[0], "  Field 1/2");
        // Words of the conversation are no title, and a dialog that we don't know is shown whole.
        let unknown = rows("• Here is how.\n\n  Skills\n  matter.\n\n\n  Rename it?\n› 1. Yes");
        assert_eq!(dialog(&unknown).len(), unknown.len());
        assert!(top_in_view(&unknown));
        // Nothing but a dialog's own rows: where it began has left the screen.
        let tall = rows("  and the rest of it\n\n› 1. Yes\n  2. No\n↓\n  enter to confirm");
        assert!(!top_in_view(&tall));
    }
}
