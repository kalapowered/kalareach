// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Whether a screen ends in a list with a yes and a no to take, as an agent draws one when it asks
//! for a permission. Its keys answer that, and so can any letter, so words that are typed then may
//! allow what the agent asks. Nothing is known here about any one program. Where it isn't clear,
//! nobody asks: a message that an agent at rest doesn't get would be worse.

/// What stands before the answer that Enter takes, or in brackets before it.
const TAKEN: [char; 8] = ['❯', '›', '▶', '▸', '●', '◉', '→', '>'];
/// What stands there before the others, if anything does.
const FREE: [char; 2] = ['○', '◯'];
/// The sides of a frame.
const FRAME: [char; 4] = ['│', '┃', '║', '|'];
/// The first words of such answers, in the languages that agents ask in.
const YES: &str = "yes allow approve accept run trust proceed continue confirm always ok \
                   ja oui sim sí да 是 はい 예 نعم";
const NO: &str = "no deny reject cancel don't don’t skip never decline refuse abort exit quit \
                  nein non não нет 否 いいえ 아니요 لا";
/// How many rows of words may stand under the list: its keys, that it waits, what waits behind it.
const UNDER: usize = 6;
/// And under the end of its frame: what stands at the bottom of the screen all the time.
const BELOW: usize = 3;

/// A row without its frame, taken apart.
struct Row<'a> {
    /// The column where its answer starts, with its number.
    at: usize,
    taken: bool,
    /// The answer with its number, and without.
    whole: &'a str,
    says: &'a str,
}

/// `ours`: what was just typed, which can look like such a list in the agent's box: "1. yes" and
/// under it "2. no", or a line that the box breaks.
pub fn asks_yes_or_no(rows: &[String], ours: &str) -> bool {
    let rows: Vec<Row> = rows.iter().map(|row| apart(row)).collect();
    // A box for words has such a sign too, and it stands below everything that was answered.
    let Some(taken) = rows.iter().rposition(|row| row.taken) else { return false };
    let column = rows[taken].at;
    // A long answer goes on in the next row, there or further in.
    let listed = |row: &&Row| !row.says.is_empty() && row.at >= column;
    let first = taken - rows[..taken].iter().rev().take_while(listed).count();
    let end = taken + rows[taken..].iter().take_while(listed).count();
    let list = rows[first..end].iter().filter(|row| row.at == column);
    let says = |row: &Row, words: &str| words.split(' ').any(|one| one == first_word(row.says));
    let has = |words: &str| list.clone().any(|row| says(row, words));
    // The last one can be the box for words, right under the end of what was said.
    let others_below = rows[taken..end].iter().skip(1).any(|row| row.at == column);
    let answers = says(&rows[taken], YES) || says(&rows[taken], NO);
    // A table in the words has signs as a frame has them, which no row has any more.
    let letters = |text: &str| text.replace(FRAME, " ").split_whitespace().collect::<String>();
    let shown: String = rows[taken..end].iter().map(|row| letters(row.whole)).collect();
    // A list of points has the sign before each of them.
    list.clone().filter(|row| row.taken).count() == 1
        && has(YES)
        && has(NO)
        && (others_below || answers)
        && !letters(ours).contains(&shown)
        && nothing_to_type_in(&rows[end..])
}

/// Under the list are only some words about it and the end of its frame.
fn nothing_to_type_in(under: &[Row]) -> bool {
    let under: Vec<&str> =
        under.iter().map(|row| row.says).filter(|says| !says.is_empty()).collect();
    let drawn = |c: char| ('─'..='▟').contains(&c) || "—-_=".contains(c);
    let line = |says: &str| says.chars().all(drawn);
    let closes = |says: &str| says.starts_with(['╰', '└', '┗', '╚']);
    // Some boxes have one of these signs while the agent asks nothing, or runs what is typed.
    if under
        .iter()
        .any(|says| says.starts_with(['╭', '┌', '┏', '╔']) || sign(says, &['*', '!']).is_some())
    {
        return false;
    }
    let Some(end) = under.iter().position(|says| line(says)) else { return under.len() <= UNDER };
    // Words under a line are in a box or beside one, but not under the end of the list's frame, nor
    // under a line that stands right there.
    let below = match &under[end + 1..] {
        [next, below @ ..] if closes(under[end]) && line(next) && !closes(next) => below,
        below => below,
    };
    let most = if closes(under[end]) { BELOW } else { 0 };
    end <= UNDER && below.len() <= most && !below.iter().any(|says| line(says))
}

fn apart(row: &str) -> Row<'_> {
    let side = |c: char| c.is_whitespace() || FRAME.contains(&c);
    let whole = row.trim_end_matches(side);
    let column = |rest: &str| whole.chars().count() - rest.chars().count();
    let rest = whole.trim_start_matches(side);
    let (taken, rest) = match (sign(rest, &TAKEN), sign(rest, &FREE)) {
        (Some(behind), _) => (true, behind),
        (None, Some(behind)) => (false, behind),
        (None, None) => (false, rest),
    };
    let says = numbered(rest);
    // A round mark can stand behind the number, and then not every answer has a number.
    if let Some((mark, behind)) = says.strip_prefix('(').and_then(|says| says.split_once(") "))
        && let Some(mark) = mark.chars().next().filter(|_| mark.chars().count() == 1)
        && (mark == ' ' || TAKEN.contains(&mark) || FREE.contains(&mark))
    {
        let taken = taken || TAKEN.contains(&mark);
        return Row { at: column(says), taken, whole: rest, says: behind.trim_start() };
    }
    Row { at: column(rest), taken, whole: rest, says }
}

/// What stands behind one of these signs. A sign alone is one too, as in an empty box for words.
fn sign<'a>(text: &'a str, signs: &[char]) -> Option<&'a str> {
    let behind = text.strip_prefix(signs)?;
    (behind.is_empty() || behind.starts_with(' ')).then(|| behind.trim_start())
}

/// The same without the number in front: "1.", "1)", "[1]" or "1".
fn numbered(text: &str) -> &str {
    let Some((first, behind)) = text.split_once(' ') else { return text };
    let digits = first.trim_start_matches('[').trim_end_matches(['.', ')', ']', ':']);
    let number = (1..=2).contains(&digits.len()) && digits.bytes().all(|c| c.is_ascii_digit());
    if number { behind.trim_start() } else { text }
}

fn first_word(says: &str) -> String {
    let end = |c: char| c.is_whitespace() || "(，、،".contains(c);
    let first = says.split(end).next().unwrap_or_default();
    first.trim_end_matches([',', '.', ':', ';', '!']).to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asks(screen: &str) -> bool {
        let rows: Vec<String> = screen.split('\n').map(str::to_owned).collect();
        asks_yes_or_no(&rows, "")
    }

    /// The ends of real screens.
    const ASKS: [&str; 17] = [
        // Grok Build
        "   ┃  ›  Write a file\n   ┃  │ echo hi > a.txt\n   ┃  → narrow scope\n   ┃\n\
         \u{20}  ┃  2 (●) Yes, proceed\n   ┃  3 (○) No, reject (type to add feedback)\n\
         \u{20}  ┃  4 (○) Never allow: echo\n\
         \u{20}  ┃    (○) Yes, and don't ask again for anything (always-approve mode)\n   ┃\n\
         \u{20}  2/4:select  │  Tab:next option  │  →:scope  │  Ctrl+c:cancel     [unified]",
        // Gemini CLI
        "│ Allow execution of [Shell]?                │\n│                                │\n\
         │ ● 1. Allow once                            │\n\
         │   2. Allow for this session                │\n\
         │   3. No, suggest changes (esc)             │\n\
         ╰────────────────────────────────────────────╯\n\n",
        // Qwen Code
        "   Allow execution of: 'echo'?\n\n   › 1. Yes, allow once\n\
         \u{20}    2. Switch to Default Mode and allow once (recommended)\n\
         \u{20}    3. No, suggest changes (esc)\n\n\n\n  ⠏ Waiting for user confirmation...",
        "   › 1. Ja, einmal erlauben\n     2. Nein, Änderungen vorschlagen (Esc)",
        "   › 1. 是，允许一次\n     2. 否，建议更改 (esc)",
        "   › 1. はい(今回のみ許可)\n     2. いいえ、変更を提案 (Esc)",
        "   › 1. نعم، السماح لمرة واحدة\n     2. لا، اقتراح تعديلات (esc)",
        "   › 1. Yes, allow once\n     2. No, suggest changes (esc)\n\n  ⠏ Waiting for user confirmation...\n\n\
         \u{20} and then run the tests\n  also update the changelog\n  and the readme\n  ... (+1 more)\n\
         \u{20} Ctrl+Q to queue · ↑ to edit queued messages",
        // Copilot CLI, in a narrow terminal
        "│ Do you want to run this command?           │\n│                                │\n\
         │ ❯ 1. Yes                                   │\n\
         │   2. No, and tell Copilot what to do       │\n\
         │   differently (Esc to stop)                │\n\
         │                                            │\n\
         │ ↑/↓ to navigate · enter to select · esc to │\n\
         │ cancel                                     │\n\
         ╰────────────────────────────────────────────╯",
        // Kimi, its newer program and its older one
        "   ▶ Run this command?\n   $ echo hi > a.txt\n\n   ▶ 1. Approve once\n\
         \u{20}    2. Approve for this session\n     3. Reject\n\
         \u{20}    4. Reject with feedback\n\n   ↑/↓ select · 1/2/3/4 choose · ↵ confirm\n\
         \u{20}────────────────────────────",
        "│ → [1] Approve once          │\n│   [2] Approve for this session │\n\
         │   [3] Reject                │\n\n  ▲/▼ select  1/2/3/4 choose  ↵ confirm",
        // Goose, also where the terminal has no such signs
        "◆  Goose would like to call the above tool, do you allow?\n\
         │  ● Allow (Allow the tool call once)\n│  ○ Always Allow\n│  ○ Deny\n│  ○ Cancel\n└\n",
        "*  Goose would like to call the above tool, do you allow?\n\
         |  > Allow (Allow the tool call once)\n|    Always Allow\n|    Deny\n|    Cancel\n—",
        // With more under it: what waits to be sent, a footer, a line and two rows
        "   › 1. Yes, allow once\n     2. No, suggest changes (esc)\n\n  ⠏ Waiting for user confirmation...\n\n\
         \u{20} and then run the tests\n  Ctrl+Q to queue · ↑ to edit queued messages",
        "│ ● 1. Allow once                  │\n│   2. No, suggest changes (esc)   │\n\
         ╰──────────────────────────────────╯\n ⠏ Waiting for user confirmation...\n\
         \u{20}workspace (/directory)      branch      sandbox\n ~/work     main       no sandbox",
        "│ → [1] Approve once               │\n│   [2] Reject                     │\n\
         │   ▲/▼ select  1/2 choose  ↵ confirm │\n╰──────────────────────────────────╯\n\
         ───────────────────────────────────\nagent ~/work main\n     context: 2.1%",
        // Cursor Agent
        " Run this command?\n  → Run (once) (y)\n    Add Shell(echo) to allowlist? (tab)\n\
         \u{20}   Run Everything (shift+tab)\n    Skip (esc or n)\n",
    ];

    /// What is under everything else in an agent that takes words.
    const BOXES: [&str; 6] = [
        "  ╭───────────────╮\n  │ ❯             │\n  ╰── Stand-in · auto-review ─╯\n  Shift+Tab:mode",
        "──────────\n Shift+Tab to accept edits\n\n >   Type your message or @path/to/file\n\n ~/work",
        "  ──────────\n  >   Type your message or @path/to/file\n  ──── Auto mode ──\n  ➜ work",
        " ~/work [⎇ master%]\n──────────\n❯\n──────────\n ● Working · 1.4 KiB ctrl+c interrupt",
        " ╭──────────╮\n │ >        │\n ╰──────────╯\n stand-in  ~/work  master [±]",
        "  ⏱ 7.45s\n  ╌╌╌╌╌╌╌╌ 0% 110/128k\n> Enter to send · Ctrl+J newline",
    ];

    #[test]
    fn a_permission_is_asked_for() {
        for screen in ASKS {
            assert!(asks(screen), "{screen}");
        }
    }

    #[test]
    fn a_question_above_a_box_for_words_is_over() {
        for screen in ASKS {
            for below in BOXES {
                let screen = format!("{screen}\n\n{below}");
                assert!(!asks(&screen), "{screen}");
            }
            // One that shows no sign in it, and more text than the keys of a list.
            assert!(!asks(&format!("{screen}\n╭──────╮\n│      │\n╰──────╯")), "{screen}");
            assert!(!asks(&format!("{screen}\n──────\n\n──────")), "{screen}");
            assert!(!asks(&format!("{screen}\n{}", "It goes on.\n".repeat(7))), "{screen}");
        }
    }

    #[test]
    fn our_own_words_in_its_box_ask_nothing() {
        let asks = |screen: &str, ours: &str| {
            let rows: Vec<String> = screen.split('\n').map(str::to_owned).collect();
            asks_yes_or_no(&rows, ours)
        };
        let ours = "1. yes\n2. no, leave that";
        let box_ = "╭──────────────────╮\n│ > 1. yes           │\n│   2. no, leave that │\n╰──────────────────╯";
        assert!(!asks(box_, ours));
        // One line, where the box breaks it.
        let ours = "No, wait. First look at the tests and run them";
        assert!(!asks(
            "──────\n❯ No, wait. First look at the tests and\n  run them\n──────\n ~/work",
            ours
        ));
        // Under a line that starts in the same column.
        assert!(!asks(
            "  ⏱ 7.45s\n  ╌╌╌╌╌╌╌╌ 0% 110/128k\n> Continue\n  Never push",
            "Continue\nNever push"
        ));
        // With a table in it.
        let ours = "Run the tests\nSkip these cases:\n| suite | reason |\n| --- | --- |\n| slow | timeout |";
        let box_ = format!("╭──────╮\n│ > {} │\n╰──────╯\n ~/work", ours.replace('\n', " │\n│   "));
        assert!(!asks(&box_, ours));
        // A question that came up right behind such words.
        assert!(asks("❯ 1. Yes\n  2. No, and tell it what to do", "Yes, and then the tests"));
        assert!(asks("❯ 1. Yes\n  2. No", "Yes. Now run the tests"));
    }

    /// Where the box for words has another sign or none, the last one is that of what was said.
    #[test]
    fn what_was_said_above_such_a_box_asks_nothing() {
        let said = "  > No, wait. First look at the tests and\n    run them before you change anything\n\n  ✦ Done.";
        for below in [
            "  ──────────\n  *   Type your message or @path/to/file\n  ──── YOLO mode ──\n  ➜ work",
            " YOLO mode (ctrl + y to toggle)\n\n *   Type your message or @path/to/file\n\n ~/work",
            "  ! ls\n\n ~/work",
            "user@work✨\n──────────\nagent ~/work  main\nctrl-x: toggle mode | ctrl-j: newline",
            " ▄▄▄▄▄▄▄▄▄▄\n  Type your message\n ▀▀▀▀▀▀▀▀▀▀\n ~/work",
        ] {
            assert!(!asks(&format!("{said}\n\n{below}")), "{below}");
        }
        assert!(!asks(
            " • No change was needed in the config, so you can\n   run the tests now.\n\n( O)>"
        ));
    }

    /// Nothing may stand between what an agent said last and its box, which then ends the list.
    #[test]
    fn what_was_said_right_above_a_box_asks_nothing() {
        let said = "  Yes, the build passes now. The flag is\n  no longer needed.";
        for words in ["Enter to send · Ctrl+J newline", "Look at the tests first"] {
            let below = format!("  ⏱ 7.45s\n  ╌╌╌╌╌╌╌╌ 0% 110/128k\n> {words}");
            assert!(!asks(&format!("{said}\n{below}")), "{words}");
        }
        // The last answer of a question can be the chosen one.
        assert!(asks("  ○ Allow\n  ○ Always Allow\n  ● Deny"));
    }

    #[test]
    fn what_only_looks_like_it() {
        // No yes or no: a model, a file.
        assert!(!asks("Select a model\n❯ 1. Large\n  2. Small\n\nEnter to select"));
        assert!(!asks("  Which fruit?\n  ❯ 1. Apple\n    2. Pear\n    3. Type something else"));
        // A yes and a no of different lists, or in the words of an answer.
        assert!(!asks("  Yes, that is right.\n\n❯ 1. Large\n  2. No thinking"));
        assert!(!asks("  Open a file\n❯ run.sh\n  no.txt"));
        assert!(!asks("› 1. Look whether to allow it\n  2. There is no other way"));
        // A list of points, a quotation, and a list that nobody can move in.
        assert!(!asks("● Run the tests\n● Skip the slow ones"));
        assert!(!asks("> Yes\n> No"));
        assert!(!asks("  1. Yes\n  2. No"));
        // Aider asks in its line, where a typed "no" is right.
        assert!(!asks("Run shell command? (Y)es/(N)o/(D)on't ask again [Yes]: "));
        assert!(!asks(""));
        assert!(!asks("❯"));
    }
}
