// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What only Claude Code's screen says: the dialogs that have no hook, the permission mode, and
//! the pickers for the model and the effort. A version that draws them otherwise is left alone.

/// A dialog that no hook reports, told by words that are on it.
pub struct Dialog {
    words: &'static [&'static str],
    /// It can also come up once Claude Code is running.
    pub later: bool,
    /// The question whether to trust the folder, which a phone can answer.
    pub trust: bool,
    pub text: &'static str,
}

const DIALOGS: [Dialog; 6] = [
    Dialog {
        words: &["trustthisfolder"],
        later: false,
        trust: true,
        text: "Claude Code asks whether you trust this folder.",
    },
    Dialog {
        words: &["selectloginmethod", "claudeaccountwithsubscription"],
        later: true,
        trust: false,
        text: "Claude Code asks you to sign in.",
    },
    Dialog {
        words: &["choosethetextstyle"],
        later: false,
        trust: false,
        text: "Claude Code wants to be set up first.",
    },
    Dialog {
        words: &["newmcpserverfoundin"],
        later: false,
        trust: false,
        text: "Claude Code asks about the tool servers of this folder.",
    },
    Dialog {
        words: &["bypasspermissionsmode", "youacceptallresponsibility"],
        later: false,
        trust: false,
        text: "Claude Code asks before it runs without permissions.",
    },
    Dialog {
        words: &["backgroundworkisrunning", "exitandstoptasks"],
        later: true,
        trust: false,
        text: "Claude Code asks what to do with the work that still runs.",
    },
];

/// Words only, in lower case, however the screen spaces them.
fn packed(rows: &[String]) -> String {
    let chars = rows.iter().flat_map(|row| row.chars());
    chars.filter(|c| !c.is_whitespace()).flat_map(char::to_lowercase).collect()
}

/// A dialog stands where the prompt and its footer stand, so a screen with the footer has none:
/// the words on it are a part of the conversation.
pub fn dialog(rows: &[String]) -> Option<&'static Dialog> {
    if mode(rows).is_some() {
        return None;
    }
    let screen = packed(rows);
    DIALOGS.iter().find(|dialog| dialog.words.iter().all(|words| screen.contains(words)))
}

/// The row that a dialog's cursor is on, as words only.
pub fn cursor(rows: &[String]) -> Option<String> {
    // The last one: a dialog is at the bottom, and a shell's prompt above it may use the same sign.
    let row = rows.iter().rev().find(|row| row.trim_start().starts_with('❯'))?;
    Some(packed(std::slice::from_ref(row)))
}

/// The permission modes: what Claude Code calls them, how their footer reads, and their name.
pub const MODES: [(&str, &str, &str); 5] = [
    ("default", "manualmodeon", "Ask first"),
    ("acceptEdits", "accepteditson", "Accept edits"),
    ("plan", "planmodeon", "Plan"),
    ("auto", "automodeon", "Auto"),
    ("bypassPermissions", "bypasspermissionson", "No permissions"),
];

/// The mode that the footer shows, if it shows one.
pub fn mode(rows: &[String]) -> Option<&'static str> {
    let footer = packed(&rows[rows.len().saturating_sub(4)..]);
    let found = MODES.iter().find(|(_, words, _)| footer.contains(words));
    found.map(|(id, ..)| *id)
}

/// The rows of the model picker, and the one that the cursor is on.
pub fn models(rows: &[String]) -> Option<(Vec<String>, usize)> {
    if !packed(rows).contains("selectmodel") {
        return None;
    }
    let (mut names, mut at) = (Vec::new(), None);
    for row in rows {
        let row = row.trim();
        let (cursor, row) = match row.strip_prefix('❯') {
            Some(rest) => (true, rest.trim_start()),
            None => (false, row),
        };
        // "5.   Haiku 5.5 ✔      Fastest for quick answers"
        let Some((number, rest)) = row.split_once('.') else { continue };
        if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        let rest = rest.trim_start();
        let name = rest.split("  ").next().unwrap_or_default().trim_end_matches('✔').trim_end();
        if cursor {
            at = Some(names.len());
        }
        names.push(name.to_owned());
    }
    Some((names, at?))
}

pub const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// Where the effort slider stands: the level under its mark.
pub fn effort(rows: &[String]) -> Option<usize> {
    let column = |row: &str, byte: usize| row[..byte].chars().count();
    let mark = rows.iter().find_map(|row| row.find('▲').map(|byte| column(row, byte)))?;
    let labels = rows.iter().find(|row| row.contains("low") && row.contains("max"))?;
    let mut from = 0;
    let mut nearest = None;
    for (level, label) in EFFORTS.iter().enumerate() {
        let byte = from + labels[from..].find(label)?;
        from = byte + label.len();
        let off = (column(labels, byte) + label.len() / 2).abs_diff(mark);
        if nearest.is_none_or(|(_, best)| off < best) {
            nearest = Some((level, off));
        }
    }
    nearest.map(|(level, _)| level)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(text: &str) -> Vec<String> {
        text.lines().map(str::to_owned).collect()
    }

    #[test]
    fn reads_the_pickers_of_claude_code() {
        let picker = rows(
            "   Select model\n     4.   Sonnet 5.6    Most efficient\n   ❯  5.   Haiku 5.5 ✔    Fastest\n     ▸    More models",
        );
        let (names, at) = models(&picker).unwrap();
        assert_eq!(names, ["Sonnet 5.6", "Haiku 5.5"]);
        assert_eq!(at, 1);
        let slider = rows(
            "   ────────── ▲ ───────────────────\n   low       medium       high       xhigh        max",
        );
        assert_eq!(effort(&slider), Some(1));
        assert_eq!(
            mode(&rows("❯\n───\n  ⏵⏵ accept edits on  (shift+tab to cycle)")),
            Some("acceptEdits")
        );
        assert!(dialog(&rows("  Trust this folder?\n  Yes, I trust  this folder")).is_some());
        assert!(dialog(&rows("❯ a prompt")).is_none());
    }
}
