// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Whether a screen that has stopped changing asks the person something: a question in a line, or
//! a question that a program draws itself. One rule for every program. Nothing is known here about
//! any one of them.

use crate::system::Modes;
use kr_vt::{names_secret, words};

/// How far above the end of the screen a drawn question is looked for.
const ABOVE: usize = 24;
/// What stands before a choice of a list: the mark of the one taken, or a round one for each.
const POINTERS: [char; 9] = ['❯', '›', '▶', '●', '◉', '○', '◯', '◻', '◼'];
/// What a program puts before a question of its own, and takes away once it is answered.
const MARKS: [&str; 2] = ["? ", "◆"];
/// How far from the end of the screen a drawn question without a list may be.
const NEAR: usize = 4;
/// What a question starts with that no "y" answers.
const ASKS_WHICH: [&str; 9] =
    ["what", "which", "who", "whom", "whose", "where", "when", "why", "how"];
/// How a program says that it waits for a key and nothing else.
const PRESS: [&str; 3] = [" press enter ", " press return ", " press any key "];
/// The names of keys, which are pressed and never typed out.
const KEYS: [&str; 8] = ["esc", "enter", "up", "down", "left", "right", "tab", "space"];

pub struct Seen<'a> {
    pub rows: &'a [String],
    /// The rows whose line goes on in the next one.
    pub wraps: &'a [u32],
    pub cols: usize,
    /// Row and column, from zero.
    pub cursor: (usize, usize),
    /// The column after the last character that shows on the cursor's row.
    pub end: usize,
    pub cursor_shown: bool,
    /// The program turned on what a program turns on to read lines itself, as a shell does.
    pub reads_lines: bool,
    /// Not known on Windows.
    pub modes: Option<Modes>,
}

#[derive(Debug, Default, PartialEq)]
pub struct Asked {
    /// The question itself.
    pub text: String,
    /// What a phone can press on it.
    pub keys: Vec<String>,
    /// Those of them that are typed as they are written: "y", "yes", "2".
    pub typed: Vec<String>,
    /// The system reads the line, so Enter goes with what is typed. A program that takes one key
    /// at a time must not get an Enter after it, which would answer the question that comes next.
    pub enter: bool,
    /// The cursor has left the line that asks, as after "Press Enter" on a line of its own.
    pub above: bool,
    /// Only a ":" says that it asks, as also a line of output does that waits for something else.
    pub unsure: bool,
    /// The row where what asks begins, which a card shows at least from.
    pub from: usize,
    /// It is in our words, about the shell's line, and not a program's question.
    pub own: bool,
}

pub fn asked(seen: &Seen) -> Option<Asked> {
    line(seen).or_else(|| drawn(seen))
}

/// The cursor stands where an answer would go, behind words that ask for one.
fn line(seen: &Seen) -> Option<Asked> {
    // A password has a line of its own on the phone.
    if seen.modes.is_some_and(|modes| modes.lines && !modes.echo) {
        return None;
    }
    let (at, column) = seen.cursor;
    if seen.end > column {
        return None;
    }
    if seen.rows.get(at)?.trim().is_empty() {
        return (column == 0).then(|| above(seen, at)).flatten();
    }
    // A question wider than the screen goes on over several rows.
    let mut start = at;
    while start > 0 && seen.wraps.contains(&(start as u32 - 1)) {
        start -= 1;
    }
    // Windows lists its answers as "[Y] Yes  [N] No:", under the question and often over two rows
    // that the screen doesn't know to be one line.
    let list = (at.saturating_sub(3)..=at)
        .find(|&row| seen.rows[row].split_whitespace().next().and_then(letter).is_some())
        .filter(|&first| seen.rows[first..=at].iter().all(|row| !row.trim().is_empty()))
        .map(|first| (first, joined(seen, first, at)))
        .filter(|(_, text)| !lettered(text).is_empty());
    let (text, question, from) = match list {
        Some((first, text)) => {
            let (from, question) = asked_over(&seen.rows[..first]);
            (text, Some(question), from)
        }
        None => (joined(seen, start, at), None, start),
    };
    let text = text.as_str();
    let named = choices(text);
    // A program that edits lines as a shell does shows its own prompt, and what is half typed
    // there is nobody's question. One that names its answers is not such a prompt.
    if seen.reads_lines && named.is_empty() {
        return None;
    }
    let gap = column - seen.end;
    let enter = |text: &str| Asked {
        text: question.clone().unwrap_or_else(|| headline(text)),
        keys: vec!["enter".to_owned()],
        from,
        ..Asked::default()
    };
    // The answer is typed and waits for its Enter.
    if gap == 0
        && let Some(question) = answered(text)
    {
        return Some(enter(question));
    }
    let last = text.chars().last()?;
    // A test's name, a shell's prompt and a note in brackets end in one too.
    let bracketed = !named.is_empty()
        || bracket(text).is_some_and(|(open, _)| text[..open].trim_end().ends_with([':', '?']));
    let asks = match last {
        '?' => gap <= 2,
        ':' => gap == 1,
        ']' | ')' => bracketed && (gap == 1 || gap == 0 && !named.is_empty()),
        // The system reads the line, so no line editor drew this prompt. "sqlite>" and ">>>" are
        // what a program shows while it waits for its next command.
        '>' => {
            gap == 1
                && seen.modes.is_some_and(|modes| modes.lines)
                && (text == ">" || text.contains(' '))
        }
        _ => !named.is_empty() && gap == 1,
    };
    if !asks {
        let previous = start.checked_sub(1).map(|row| seen.rows[row].as_str());
        return presses(text, previous).then(|| enter(text));
    }
    // A share that is done and a bar end like a question too.
    let bare = !text.chars().any(char::is_alphabetic);
    if matches!(last, ':' | ']' | ')') && named.is_empty() && (text.contains('%') || bare) {
        return None;
    }
    if named.is_empty() {
        // What shows as it is typed is no password, so a yes or no may name one.
        let shows = seen.modes.is_some_and(|modes| modes.lines && modes.echo);
        // "Again:" under "Password: ***".
        let after_secret = last == ':'
            && !shows
            && start.checked_sub(1).is_some_and(|row| names_secret(&seen.rows[row]));
        if names_secret(text) && !(last == '?' && shows) || after_secret {
            return None;
        }
    }
    // A list above gives the answers unless the question is a yes or no: a script may print its
    // plan as a list and then ask "Continue?".
    let listed = named.is_empty() && (!takes_yes(text) || picks(text));
    let (numbers, first) = match listed {
        true => numbers(&seen.rows[..start]),
        false => (Vec::new(), start),
    };
    // Whoever picks from a list has to see all of it.
    let from = if numbers.is_empty() { from } else { from.min(first) };
    let mut choices = [named, numbers.clone()].concat();
    if choices.is_empty() && takes_yes(text) {
        choices = vec!["y".to_owned(), "n".to_owned()];
    }
    let unsure = last == ':' && choices.is_empty();
    // A question that a program drew itself may take one key, and some of those do.
    let drawn = MARKS.iter().any(|mark| text.starts_with(mark));
    let says_line = !drawn && read_as_line(text);
    let text = question.unwrap_or_else(|| headline(text));
    // "#?" and ">" say nothing to somebody who doesn't see the screen.
    let text = match text.chars().any(char::is_alphabetic) {
        true => text,
        false if numbers.is_empty() => "Waits for your answer".to_owned(),
        false => "Choose a number".to_owned(),
    };
    let mut keys = choices.clone();
    keys.push("enter".to_owned());
    let whole = match seen.modes {
        Some(modes) => modes.lines && modes.echo,
        None => says_line,
    };
    Some(Asked { text, keys, typed: choices, enter: whole, above: false, unsure, from, own: false })
}

/// The text of the rows of one line.
fn joined(seen: &Seen, from: usize, to: usize) -> String {
    let mut text = String::new();
    for (row, part) in seen.rows[from..=to].iter().enumerate() {
        text.push_str(part);
        // A space at the end of a row that goes on isn't part of the row's text.
        if from + row < to && part.chars().count() < seen.cols {
            text.push(' ');
        }
    }
    text.trim().to_owned()
}

/// The question over a list of answers and its row: the nearest line that ends in "?", else the one
/// right above.
fn asked_over(above: &[String]) -> (usize, String) {
    let near =
        || above.iter().enumerate().rev().take(6).take_while(|(_, row)| !row.trim().is_empty());
    let found = near().find(|(_, row)| row.trim_end().ends_with('?')).or_else(|| near().next());
    found.map_or_else(
        || (above.len(), "Choose an answer".to_owned()),
        |(at, row)| (at, row.trim().to_owned()),
    )
}

/// The cursor stands under the line that asks: "Press Enter to continue", or "Go on? (y/n)" with
/// its answer read on the next row.
fn above(seen: &Seen, at: usize) -> Option<Asked> {
    let row = at.checked_sub(1)?;
    let text = seen.rows[row].trim();
    let previous = row.checked_sub(1).map(|row| seen.rows[row].as_str());
    if presses(text, previous) {
        let keys = vec!["enter".to_owned()];
        let text = headline(text);
        return Some(Asked { text, keys, above: true, from: row, ..Asked::default() });
    }
    let named = choices(text);
    let yes = named.iter().any(|choice| choice.eq_ignore_ascii_case("y") || choice == "yes");
    let whole = seen.modes.is_some_and(|modes| modes.lines && modes.echo);
    (whole && yes && text.ends_with(['?', ':', ']', ')'])).then(|| {
        let keys = [named.as_slice(), &["enter".to_owned()]].concat();
        let (text, typed) = (headline(text), named);
        Asked { text, keys, typed, enter: true, above: true, unsure: false, from: row, own: false }
    })
}

/// The question, when what stands behind it is one of its answers, typed already.
fn answered(text: &str) -> Option<&str> {
    let (question, answer) = text.rsplit_once(' ')?;
    let question = question.trim_end();
    let named = choices(question);
    let one = named.iter().any(|choice| choice.eq_ignore_ascii_case(answer))
        || named.is_empty() && takes_yes(question) && matches!(answer, "y" | "Y" | "n" | "N");
    one.then_some(question)
}

/// The words alone, without the mark that some put before a question and what a program says
/// about its keys behind it.
fn headline(text: &str) -> String {
    // The terminal shows Ctrl+C where it was pressed, as before cmd's "Terminate batch job (Y/N)?".
    let mut text = text.trim_start_matches("^C").trim_start_matches(['?', '◆', ' ']);
    // What starts with "[" is a list of answers, with nothing to cut behind it.
    let hint = if text.starts_with('[') { "" } else { "  [" };
    for behind in [hint, " › ", " » "].into_iter().filter(|behind| !behind.is_empty()) {
        text = text.split(behind).next().unwrap_or(text);
    }
    text.trim_end().to_owned()
}

fn presses(text: &str, previous: Option<&str>) -> bool {
    let text = words(text);
    // One of several lines that each start by naming a key is a list of keys, not a wait.
    PRESS.iter().any(|press| text.contains(press))
        // What a key would only interrupt goes on by itself and waits for nobody.
        && !text.contains(" to interrupt ")
        && !previous.is_some_and(|previous| words(previous).starts_with(" press "))
}

/// Yes or no with the default marked, or spelled out. Such a question is read as a line, so it gets
/// its Enter also where the terminal can't tell: on Windows, and where sudo and its like give what
/// they run a terminal of its own.
pub fn read_as_line(text: &str) -> bool {
    // cmd asks "(Y/N)" after Ctrl+C in a batch file.
    let forms = ["[Y/n]", "[y/N]", "(Y/n)", "(y/N)", "(Y/N)", "yes/no", "[default="];
    forms.iter().any(|form| text.contains(form))
}

/// The same for a question of cmd, whose `set /p` reads a line, whatever its words. What it runs
/// counts as cmd too, and `choice` takes one key: it ends in "[Y,N]?".
pub fn cmd_reads_line(text: &str) -> bool {
    text.to_ascii_lowercase().contains("(y/n)") && !text.ends_with("]?")
}

/// Whether the question asks for one of several: "Your choice?", "Pick a number?".
fn picks(text: &str) -> bool {
    let text = words(text);
    [" which ", " select ", " choose ", " pick ", " choice ", " number "]
        .iter()
        .any(|word| text.contains(word))
}

/// A question that names no answers and ends in "?": "rm: remove regular file 'x'?" takes a "y",
/// "What is your name?" doesn't, and neither does "(E)dit or (Q)uit?".
fn takes_yes(text: &str) -> bool {
    // After the name of the program that asks.
    let question = text.rsplit(": ").next().unwrap_or(text);
    let first = question.split(|c: char| !c.is_alphabetic()).find(|word| !word.is_empty());
    let which = first.is_some_and(|first| ASKS_WHICH.contains(&first.to_lowercase().as_str()));
    let letters: Vec<char> = text.chars().collect();
    let menu = letters
        .windows(3)
        .any(|three| three[0] == '(' && three[1].is_alphabetic() && three[2] == ')');
    text.ends_with('?') && text.chars().any(char::is_alphabetic) && !which && !menu
}

/// Where the last pair of brackets opens and closes.
fn bracket(text: &str) -> Option<(usize, usize)> {
    let end = text.rfind([']', ')'])?;
    let mut depth = 0;
    let start = text[..=end].char_indices().rev().find_map(|(at, c)| {
        match c {
            ']' | ')' => depth += 1,
            '[' | '(' => depth -= 1,
            _ => {}
        }
        (depth == 0).then_some(at)
    })?;
    Some((start, end))
}

/// The letter of "[Y]" or "[?]".
fn letter(word: &str) -> Option<String> {
    match word.as_bytes() {
        [b'[', letter, b']'] if letter.is_ascii_alphabetic() || *letter == b'?' => {
            Some(char::from(letter.to_ascii_lowercase()).to_string())
        }
        _ => None,
    }
}

/// The answers of a line that starts with them: "[Y] Yes  [N] No".
fn lettered(text: &str) -> Vec<String> {
    let mut words = text.split_whitespace().map(letter).peekable();
    if words.peek().is_none_or(Option::is_none) {
        return Vec::new();
    }
    let letters: Vec<String> = words.flatten().collect();
    if letters.len() > 1 { letters } else { Vec::new() }
}

/// The answers that the question names itself: "[Y/n]", "(yes/no)", "[y,n,q,/,?]", "y/n", or a
/// list of them, "[Y] Yes  [N] No".
fn choices(text: &str) -> Vec<String> {
    let listed = lettered(text);
    if !listed.is_empty() {
        return listed;
    }
    let bare = text.split_whitespace().next_back().map(|word| word.trim_end_matches([':', '?']));
    let inside = match bare {
        Some(word) if ["y/n", "yes/no"].iter().any(|pair| word.eq_ignore_ascii_case(pair)) => word,
        _ => match bracket(text) {
            Some((start, end)) => &text[start + 1..end],
            None => return Vec::new(),
        },
    };
    let parts: Vec<&str> = inside
        // git's list has "/" for one of its answers.
        .split(if inside.contains(',') { ',' } else { '/' })
        .map(str::trim)
        // "[fingerprint]" stands for something to type.
        .filter(|part| !part.starts_with(['[', '<']))
        .collect();
    let word = |part: &&str| {
        !part.is_empty()
            && part.len() <= 5
            && (part.chars().all(|c| c.is_ascii_alphabetic() || c == '?') || *part == "/")
            && !KEYS.contains(&part.to_ascii_lowercase().as_str())
    };
    if parts.len() < 2 || !parts.iter().all(word) {
        return Vec::new();
    }
    // "[Y/n]" names the answer that Enter takes by its capital, and it is typed as "y". "p" and
    // "P" of one list are two answers.
    parts
        .iter()
        .map(|part| {
            let lower = part.to_ascii_lowercase();
            let twice = parts.iter().filter(|other| other.eq_ignore_ascii_case(part)).count() > 1;
            if part.len() == 1 && !twice { lower } else { (*part).to_owned() }
        })
        .collect()
}

/// The numbers of a list that stands right above the question, as `select` prints one.
fn numbers(above: &[String]) -> (Vec<String>, usize) {
    let number = |word: &str| {
        let digit = word.strip_suffix([')', '.'])?;
        (digit.len() == 1 && digit != "0" && digit.chars().all(|c| c.is_ascii_digit()))
            .then(|| digit.to_owned())
    };
    let listed = |row: &String| row.split_whitespace().next().and_then(number).is_some();
    let end = above.iter().rposition(|row| !row.trim().is_empty()).map_or(0, |at| at + 1);
    let first = above[..end].iter().rposition(|row| !listed(row)).map_or(0, |at| at + 1);
    let rows = above[first..end].iter();
    let mut found: Vec<String> =
        rows.flat_map(|row| row.split_whitespace().filter_map(number)).collect();
    found.sort();
    found.dedup();
    let list = found.len() > 1 && found[0] == "1";
    if list { (found, first) } else { (Vec::new(), above.len()) }
}

/// A question that a program draws itself: it takes every key and has hidden the cursor, and
/// marks the question, as for a list to move in, a "No / Yes" or a line to type in.
fn drawn(seen: &Seen) -> Option<Asked> {
    let modes = seen.modes?;
    // A line to type in that the program draws itself keeps the cursor on it, and may show a
    // suggestion behind the cursor.
    let typing =
        seen.cursor_shown && seen.rows.get(seen.cursor.0).is_some_and(|row| row.starts_with("? "));
    if modes.lines || modes.echo || seen.cursor_shown && !typing {
        return None;
    }
    let last = seen.rows.iter().rposition(|row| !row.trim().is_empty())?;
    let first = last.saturating_sub(ABOVE);
    let frame = |c: char| c.is_whitespace() || "│┃║".contains(c);
    let rows: Vec<&str> =
        seen.rows[first..=last].iter().map(|row| row.trim_matches(frame)).collect();
    // Older text of the screen may look like a list too, so only a marked question counts.
    let at = rows.iter().rposition(|row| MARKS.iter().any(|mark| row.starts_with(mark)))?;
    let listed =
        rows[at + 1..].iter().any(|row| row.starts_with(POINTERS) || row.starts_with("> "));
    if !listed && rows.len() - 1 - at > NEAR {
        return None;
    }
    let named = choices(rows[at]);
    if named.is_empty() && names_secret(rows[at]) {
        return None;
    }
    let owned = |keys: &[&str]| keys.iter().map(|key| (*key).to_owned()).collect::<Vec<_>>();
    let (keys, typed) = if listed {
        let mut keys = owned(&["up", "down", "left", "right", "enter", "esc"]);
        let space = |row: &&str| {
            let words = words(row);
            words.contains(" press space ") || words.contains(" space to ")
        };
        if rows[at..].iter().any(space) {
            keys.push("space".to_owned());
        }
        (keys, Vec::new())
    } else {
        // Choices side by side or on rows of their own with nothing but colour to say which is
        // taken, which a card doesn't show. So none of them can be taken from it.
        let lines =
            rows[at + 1..].iter().filter(|row| row.chars().any(char::is_alphanumeric)).count();
        if named.is_empty() && (rows[at].contains(" / ") || lines > 1) {
            (owned(&["esc"]), Vec::new())
        } else {
            ([named.clone(), owned(&["enter", "esc"])].concat(), named)
        }
    };
    Some(Asked { text: headline(rows[at]), keys, typed, from: first + at, ..Asked::default() })
}

#[cfg(test)]
mod tests {
    use super::*;

    const WHOLE: Modes = Modes { lines: true, echo: true };
    const EDITOR: Modes = Modes { lines: false, echo: false };

    fn rows(screen: &str) -> Vec<String> {
        screen.split('\n').map(str::to_owned).collect()
    }

    /// The cursor stands `gap` columns behind the last row.
    fn see(screen: &str, gap: usize, modes: Modes) -> Option<Asked> {
        let rows = rows(screen);
        let at = rows.len() - 1;
        let end = rows[at].trim_end().chars().count();
        let seen = Seen {
            rows: &rows,
            wraps: &[],
            cols: 80,
            cursor: (at, end + gap),
            end,
            cursor_shown: true,
            reads_lines: false,
            modes: Some(modes),
        };
        asked(&seen)
    }

    fn keys(screen: &str, modes: Modes) -> Vec<String> {
        see(screen, 1, modes).map(|asked| asked.keys).unwrap_or_default()
    }

    /// What a program that takes the keys raw and hides the cursor has drawn.
    fn hidden(screen: &str) -> Option<Asked> {
        let rows = rows(screen);
        let seen = Seen {
            rows: &rows,
            wraps: &[],
            cols: 80,
            // Below what was drawn, where such a program leaves it.
            cursor: (rows.len(), 0),
            end: 0,
            cursor_shown: false,
            reads_lines: false,
            modes: Some(EDITOR),
        };
        asked(&seen)
    }

    #[test]
    fn the_questions_of_ordinary_programs() {
        assert_eq!(keys("Continue? [Y/n]", WHOLE), ["y", "n", "enter"]);
        assert_eq!(see("Continue? [Y/n]", 0, WHOLE).expect("asks").keys, ["y", "n", "enter"]);
        assert_eq!(keys("Continue? y/n", WHOLE), ["y", "n", "enter"]);
        assert_eq!(
            keys("Are you sure you want to continue connecting (yes/no/[fingerprint])?", WHOLE),
            ["yes", "no", "enter"]
        );
        assert_eq!(
            keys("(1/2) Stage this hunk [y,n,q,a,d,j,J,g,/,e,p,P,?]?", WHOLE),
            ["y", "n", "q", "a", "d", "j", "J", "g", "/", "e", "p", "P", "?", "enter"]
        );
        assert_eq!(keys("rm: remove regular empty file 'x'?", WHOLE), ["y", "n", "enter"]);
        assert_eq!(keys("Change the password for ann?", WHOLE), ["y", "n", "enter"]);
        assert_eq!(keys("Change (N)ame, (E)mail or (Q)uit?", WHOLE), ["enter"]);
        assert_eq!(keys("What is your name?", WHOLE), ["enter"]);
        assert_eq!(keys("  Enter a value:", WHOLE), ["enter"]);
        assert_eq!(keys("package name: (pkg)", EDITOR), ["enter"]);
        assert_eq!(keys("Ok to proceed? (y)", EDITOR), ["enter"]);
        let gh = see("? Authenticate Git with your GitHub credentials? (Y/n)", 1, EDITOR);
        assert_eq!(gh.expect("asks").text, "Authenticate Git with your GitHub credentials? (Y/n)");
        assert_eq!(keys("\tFull Name []:", WHOLE), ["enter"]);
        assert_eq!(keys(">", WHOLE), ["enter"]);
        assert_eq!(keys("What now>", WHOLE), ["enter"]);
        let select = see("1) red\n2) green\n3) blue\n#?", 1, WHOLE).expect("asks");
        assert_eq!(select.keys, ["1", "2", "3", "enter"]);
        assert_eq!(select.text, "Choose a number");
        // A plan that is printed as a list is not what a yes or no is picked from.
        let plan = "1. Remove the cache\n2. Reinstall\n";
        for question in ["Continue?", "Proceed?", "Are you sure?", "Do you want to go on?", "OK?"] {
            assert_eq!(keys(&format!("{plan}{question}"), WHOLE), ["y", "n", "enter"]);
        }
        for question in ["Which one?", "Your choice?", "Pick a number?", "Enter selection:"] {
            assert_eq!(keys(&format!("{plan}{question}"), WHOLE), ["1", "2", "enter"]);
        }
        assert_eq!(keys("Press [ENTER] to continue or Ctrl-c to cancel it.", WHOLE), ["enter"]);
        assert_eq!(keys("Save the password? [y/N]", WHOLE), ["y", "n", "enter"]);
        // Also under the command that printed it.
        let pressed = see("$ ask 'Press Enter to go on'\nPress Enter to go on", 0, WHOLE);
        assert_eq!(pressed.expect("asks").keys, ["enter"]);
        let stopped = see("^CTerminate batch job (Y/N)?", 1, WHOLE).expect("asks");
        assert_eq!(stopped.text, "Terminate batch job (Y/N)?");
        assert!(see("description:", 1, WHOLE).expect("asks").unsure);
        assert!(!see("version: (1.0.0)", 1, WHOLE).expect("asks").unsure);
    }

    #[test]
    fn a_list_of_answers_is_asked_with_the_question_over_it() {
        let question = "Are you sure you want to perform this action?";
        let above = format!("Confirm\n{question}\nPerforming the operation \"Remove File\".\n");
        let one = "[Y] Yes  [A] Yes to All  [N] No  [L] No to All  [S] Suspend  [?] Help \
                   (default is \"Y\"):";
        // The same on a screen too narrow for one row.
        let two = one.replace("  [S]", "\n[S]");
        for list in [one, two.as_str()] {
            let asked = see(&format!("{above}{list}"), 1, WHOLE).expect("asks");
            assert_eq!(asked.text, question);
            assert_eq!(asked.keys, ["y", "a", "n", "l", "s", "?", "enter"]);
        }
        let terms = "Do you agree to all the source agreements terms?";
        let asked = see(&format!("{terms}\n[Y] Yes  [N] No:"), 1, WHOLE).expect("asks");
        assert_eq!(
            (asked.text.as_str(), asked.keys),
            (terms, vec!["y".into(), "n".into(), "enter".into()])
        );
        let typed = see(&format!("{terms}\n[Y] Yes  [N] No: y"), 0, WHOLE).expect("asks");
        assert_eq!((typed.text.as_str(), typed.keys), (terms, vec!["enter".into()]));
    }

    #[test]
    fn enter_goes_only_with_a_line_that_the_system_reads() {
        let line = see("Continue? [y/N]", 1, WHOLE).expect("asks");
        assert!(line.enter);
        assert_eq!(line.typed, ["y", "n"]);
        let one = see("Continue? [y/N]", 1, Modes { lines: false, echo: false }).expect("asks");
        assert!(!one.enter);
        // Typed by itself, the answer then waits for an Enter of its own.
        let typed = see("Continue? [y/N] y", 0, EDITOR).expect("asks");
        assert_eq!(typed.keys, ["enter"]);
        assert_eq!(typed.text, "Continue? [y/N]");
    }

    #[test]
    fn on_windows_the_words_say_that_a_line_is_read() {
        let enter = |text: &str| {
            let screen = rows(text);
            let end = text.chars().count();
            let seen = Seen {
                rows: &screen,
                wraps: &[],
                cols: 80,
                cursor: (0, end + 1),
                end,
                cursor_shown: true,
                reads_lines: false,
                modes: None,
            };
            let asked = asked(&seen).expect("asks");
            assert_eq!(asked.typed, ["y", "n"]);
            asked.enter
        };
        assert!(enter("Start Codex now? [y/N]:"));
        assert!(!enter("Go on? [y,n]"));
        // Anything else may take one key. cmd's own `set /p` doesn't.
        assert!(!enter("Go on (y/n)?"));
        assert!(cmd_reads_line("Go on (y/n)?") && !cmd_reads_line("Go on (y/n) [Y,N]?"));
        // Some that draw their question take the "y" alone, and the next one would get the Enter.
        assert!(!enter("? Can I go on? » (y/N)"));
    }

    #[test]
    fn what_only_looks_like_one() {
        // A progress bar ends without the space that a person's answer would follow.
        assert_eq!(see("0% [Waiting for headers]", 0, WHOLE), None);
        assert_eq!(see("Receiving objects:  45% (123/273)", 0, WHOLE), None);
        assert_eq!(see("Downloading (45%):", 1, WHOLE), None);
        assert_eq!(see("[#####     ]", 1, WHOLE), None);
        assert_eq!(see("checking for gcc...", 1, WHOLE), None);
        // A test that runs, a shell's prompt, and the prompts that programs take commands at.
        assert_eq!(see("tests/test_a.py::test_x[case1]", 1, WHOLE), None);
        assert_eq!(see("[root@esx:~]", 1, EDITOR), None);
        assert_eq!(see("sqlite>", 1, WHOLE), None);
        assert_eq!(see(">>>", 1, WHOLE), None);
        assert_eq!(see("(Pdb)", 1, WHOLE), None);
        assert_eq!(see(">", 1, EDITOR), None);
        assert_eq!(see("ann@studio:~$", 1, EDITOR), None);
        // A watch mode that goes on by itself.
        assert_eq!(see("Press <enter> to interrupt…", 0, EDITOR), None);
        // Secrets, also when a program reads them key by key.
        assert_eq!(see("New password:", 1, Modes { lines: true, echo: false }), None);
        assert_eq!(see("Password?", 1, EDITOR), None);
        assert_eq!(see("API key:", 1, EDITOR), None);
        assert_eq!(see("Password: ****\nAgain:", 1, EDITOR), None);
        assert_eq!(see("1) work\n2) home\nPassword:", 1, EDITOR), None);
        assert_eq!(see("? Paste your authentication token:", 1, EDITOR), None);
        // A list of keys, and a list further up under a program that hides the cursor.
        let tests = "› Press a to run all tests.\n› Press Enter to run one.";
        assert_eq!(see(tests, 1, EDITOR), None);
        assert_eq!(hidden("What is your name? Ann\n> blue\n$ npm create vite\n\n|"), None);
    }

    #[test]
    fn a_drawn_question_is_asked_in_its_own_words() {
        let list = hidden(
            "◇  Project name:\n│  demo\n│\n◆  Select a framework:\n│  ● Vanilla\n│  ○ Vue\n└",
        )
        .expect("a list");
        assert_eq!(list.text, "Select a framework:");
        assert_eq!(list.keys, ["up", "down", "left", "right", "enter", "esc"]);
        // The same with its choices side by side and the second one taken.
        assert_eq!(hidden("◆  Start now?\n│  ○ Yes / ● No\n└").expect("asks").text, "Start now?");
        assert_eq!(
            hidden("◆  Project name:\n│  vite-project\n└").expect("asks").keys,
            ["enter", "esc"]
        );
        // Nothing on a card would show which of the two is taken, so neither can be taken.
        assert_eq!(hidden("? Use TypeScript? › No / Yes").expect("asks").keys, ["esc"]);
        assert_eq!(hidden("? Deploy?\n  No\n  Yes").expect("asks").keys, ["esc"]);
        // A line to type in, with its suggestion behind the cursor.
        let line = rows("? What is your project named? › my-app");
        let typing = Seen {
            rows: &line,
            wraps: &[],
            cols: 80,
            cursor: (0, 32),
            end: 38,
            cursor_shown: true,
            reads_lines: false,
            modes: Some(EDITOR),
        };
        let name = asked(&typing).expect("asks");
        assert_eq!(name.text, "What is your project named?");
        assert_eq!(name.keys, ["enter", "esc"]);
        let sure = hidden("? Delete it? › (y/N)").expect("asks");
        assert_eq!(sure.keys, ["y", "n", "enter", "esc"]);
        assert!(!sure.enter);
    }
}
