// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What to call a menu of Codex's that no request of its server explains: the update offer, folder
//! trust, sign-in and the like, and where its dialog begins. The phone shows that piece of the screen
//! with its keys.

/// What the card of the update offer is called.
pub const UPDATE: &str = "Codex offers an update.";
/// What Codex writes while it updates itself.
const UPDATING: &str = "Updating Codex via";
/// Where the API key is typed, which takes words and keeps them as the key.
const API_KEY: &str = "Paste or type your API key";

/// Words on the screen, and what to call it.
const KNOWN: [(&str, &str); 13] = [
    // Not its title, which a note in the conversation repeats.
    ("Skip until next version", UPDATE),
    ("Trust this folder?", "Codex asks whether you trust this folder."),
    // The steps of the first start. A sign-in through the browser ends at an address of the
    // computer, which a phone can't open: Codex's other way works from anywhere. These two come
    // before "Sign in with", which both screens say too.
    (CODE, "Open the link and enter the code. Codex goes on by itself."),
    (BROWSER, "A phone can't finish this one. Press Esc, then Sign in with Device Code."),
    (API_KEY, "Open the terminal to type your API key."),
    ("Sign in with", "Codex needs you to sign in. From a phone, choose Sign in with Device Code."),
    ("Sign in another way", "Codex needs you to sign in."),
    ("Hooks need review", "Codex asks you to look at new hooks."),
    ("Lifecycle hooks from config", "Codex shows its hooks."),
    ("Approaching rate limits", "Codex says that you are near your usage limit."),
    ("reached your workspace", "Codex says that your workspace reached its limit."),
    ("Resume a previous session", "Codex shows its list of conversations."),
    ("is no longer available", "Codex says that your model is gone."),
];

/// Codex waits while the person signs in somewhere else: with a code, or in a browser.
const CODE: &str = "Enter this one-time code";
const BROWSER: &str = "Finish signing in via your browser";

/// On such a screen only Esc does anything, although its two steps have numbers.
pub fn only_back(rows: &[String]) -> bool {
    rows.iter().any(|row| row.contains(CODE) || row.contains(BROWSER))
}

/// Entries that Codex lets no digit alone take, so that no stray reply of a terminal can say yes:
/// the digit only moves the mark to them. The same in every version that writes them so.
const NEEDS_ENTER: [&str; 7] = [
    "Trust and continue",
    "Trust all and continue",
    "Use non-admin sandbox",
    "Use Codex with non-admin sandbox",
    "Acknowledge findings and continue",
    "Update and exit",
    "Discard and exit",
];

/// The digit of such an entry on these rows. Enter has to follow it, so that its button does what
/// it says.
pub fn confirms(rows: &[String]) -> Option<char> {
    rows.iter().find_map(|row| {
        let row = row.trim_start_matches(|c: char| c.is_whitespace() || c == '›');
        let digit = row.chars().next().filter(char::is_ascii_digit)?;
        let label = row[1..].strip_prefix(". ")?;
        let named = NEEDS_ENTER.iter().any(|entry| {
            // Alone, or before what it says about itself.
            let rest = label.strip_prefix(entry);
            rest.is_some_and(|rest| {
                rest.is_empty() || rest.starts_with("  ") || rest.starts_with(" (")
            })
        });
        named.then_some(digit)
    })
}

/// The sign-in screens mark the chosen line with ">", where Codex elsewhere and the phone's buttons
/// have "›".
pub fn marked(rows: &[String]) -> Vec<String> {
    let mark = |row: &String| match row.strip_prefix("> ") {
        Some(rest) if rest.starts_with(|c: char| c.is_ascii_digit()) => format!("› {rest}"),
        _ => row.clone(),
    };
    rows.iter().map(mark).collect()
}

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

/// Whether Codex's box for a message is on the screen, so that words typed now go into it.
/// Its update offer, whether to trust the folder, a sign-in and its lists hide the cursor, or
/// have no box, and may answer to Enter.
pub fn takes_words(rows: &[String], cursor_shown: bool) -> bool {
    cursor_shown && the_box(rows).is_some() && !rows.iter().any(|row| row.contains(API_KEY))
}

/// Whether Codex is past its start. Before that it already draws a box to write in, with only
/// "? for shortcuts" under it, and can put its offer to update or its question about the folder in
/// its place seconds later, where the Enter of a message that is on its way would answer. A Codex
/// that is up has its model and folder, or more hints, under the box.
pub fn is_up(rows: &[String], cursor_shown: bool) -> bool {
    takes_words(rows, cursor_shown)
        && the_box(rows).is_some_and(|at| {
            let under = &rows[at + 1..];
            // Somebody pressed Enter in the box of its start, which says so with such a dot too.
            under.iter().any(|row| row.contains(" · ") && !row.contains("Waiting for startup"))
        })
}

/// The row of the box: it starts with Codex's mark, which is another one at Ultra effort. A
/// menu's chosen line has a number after it.
fn the_box(rows: &[String]) -> Option<usize> {
    rows.iter().rposition(|row| {
        let Some(rest) = row.strip_prefix(['›', '»']) else { return false };
        let numbered = rest.trim_start().split_once('.');
        !numbered.is_some_and(|(number, _)| number.parse::<u8>().is_ok())
    })
}

/// Whether the update offer is up with "Update now" lit, as Codex draws it first.
pub fn offers_to_update(rows: &[String]) -> bool {
    // Not a conversation in the list to resume that is called "Update now".
    rows.iter().any(|row| row.trim_start().starts_with("› 1. Update now"))
        && rows.iter().any(|row| row.contains("Skip until next version"))
}

pub fn updating(rows: &[String]) -> bool {
    rows.iter().any(|row| row.starts_with(UPDATING))
}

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
    fn leads_a_phone_through_the_first_start() {
        // As Codex 0.180 shows them.
        let pick = rows(
            "  Sign in with ChatGPT to use Codex\n\n> 1. Sign in with ChatGPT\n\n  2. Sign in with \
             Device Code\n\n  3. Sign in another way",
        );
        assert!(
            name(&pick).is_some_and(|called| called.contains("choose Sign in with Device Code"))
        );
        assert_eq!(marked(&pick)[2], "› 1. Sign in with ChatGPT");
        assert!(!only_back(&pick));
        let code = rows(
            "  Finish signing in via your browser\n\n  1. Open this link\n\n  2. Enter this one-time \
             code after you are signed in\n  Press esc to cancel",
        );
        assert_eq!(name(&code), Some("Open the link and enter the code. Codex goes on by itself."));
        assert!(only_back(&code));
        let browser = rows(
            "  Finish signing in via your browser\n\n  Press esc and choose Sign in with Device Code.",
        );
        assert!(name(&browser).is_some_and(|called| called.starts_with("A phone can't finish")));
        assert!(only_back(&browser));
        assert_eq!(confirms(&pick), None);
    }

    #[test]
    fn takes_words_only_at_its_box() {
        let composer = rows("• Done.\n\n› Ask Codex to do anything\n\n  gpt-6 · ~/work");
        assert!(takes_words(&composer, true));
        // A dialog below the conversation hides the cursor.
        assert!(!takes_words(&composer, false));
        for dialog in [
            "  Update available · 1 → 2\n› 1. Update now (runs `npm install`)\n  2. Skip",
            "> You are in /tmp\n\n› 1. Yes, continue\n  2. No, quit",
            "  Paste or type your API key\n› sk-",
            "ready> codex\n",
            "Starting Codex ...",
        ] {
            assert!(!takes_words(&rows(dialog), true), "{dialog}");
        }
        assert!(is_up(&composer, true));
        // The box of its start, and then the same with a menu that has a middle dot.
        assert!(!is_up(
            &rows("  >_ OpenAI Codex\n› Ask Codex to do anything\n  ? for shortcuts"),
            true
        ));
        assert!(!is_up(&rows("› 1. Update now\n  2. Skip\n  enter continue · esc skip"), false));
        assert!(!is_up(&rows("› fix it\n  Waiting for startup · esc cancel"), true));
        assert!(is_up(&rows("» Ask Codex to do anything\n  gpt-6 · ~/work"), true));
        assert!(!offers_to_update(&rows("› 1. Update now\n  2. Another conversation")));
        let offer = "  Update available\n› 1. Update now\n  2. Skip\n  3. Skip until next version";
        assert!(offers_to_update(&rows(offer)));
        let skipped = "  1. Update now\n› 2. Skip\n  3. Skip until next version";
        assert!(!offers_to_update(&rows(skipped)));
    }

    #[test]
    fn sends_enter_only_where_a_digit_does_not_answer() {
        let trust = rows("  Trust this folder?\n\n› 1. Trust and continue\n  2. Back to the list");
        assert_eq!(confirms(&trust), Some('1'));
        let hooks = rows("  Hooks need review\n› 1. Review hooks\n  2. Trust all and continue");
        assert_eq!(confirms(&hooks), Some('2'));
        let sandbox = rows("  2. Use non-admin sandbox (higher risk if prompt injected)");
        assert_eq!(confirms(&sandbox), Some('2'));
        // A digit takes these by itself: a second key would answer what comes next.
        let update = rows("› 1. Update now\n  2. Skip\n  3. Skip until next version");
        assert_eq!(confirms(&update), None);
        assert_eq!(confirms(&rows("› 1. Trust and continued work")), None);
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
