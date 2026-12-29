// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A numbered menu on a program's screen, read into its choices, so that a phone can offer them by
//! their words instead of bare digits.

/// One choice of a menu, and the key that takes it.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct MenuChoice {
    pub key: String,
    pub label: String,
    /// What the screen says about the choice, under it or beside it. Often empty.
    pub detail: String,
}

/// The marks that stand before the choice that is picked.
const CURSORS: [char; 3] = ['❯', '›', '▶'];

/// The keys that a choice names after itself, as in "Yes, proceed (y)".
const HINTS: [&str; 9] = ["y", "n", "a", "p", "d", "esc", "enter", "tab", "shift+tab"];

/// Words that no label ends with, so what follows on the next line belongs to it.
const OPEN: [&str; 14] =
    ["a", "an", "and", "as", "at", "for", "from", "in", "of", "on", "or", "tell", "the", "to"];

/// The choices of the numbered menu on these rows of a screen, or none when there is no clear one:
/// numbers that run from 1 (a list that has scrolled starts higher), the cursor on one of them,
/// and every number among the keys.
#[uniffi::export]
pub fn menu_choices(rows: Vec<String>, keys: Vec<String>) -> Vec<MenuChoice> {
    let mut menu = Menu::default();
    let mut found = Vec::new();
    for row in &rows {
        // A box around the dialog is not a part of it. Columns stay where they are.
        let row: String = row.chars().map(|c| if "│┃║".contains(c) { ' ' } else { c }).collect();
        let row = row.trim_end();
        let indent = row.chars().take_while(|c| c.is_whitespace()).count();
        match numbered(row) {
            Some(line) if line.number == 1 => {
                menu.end(&mut found);
                menu.begin(line);
            }
            Some(line) if line.column == menu.column && line.number == menu.next() => {
                menu.add(line)
            }
            // A number out of turn: this is no menu to read.
            Some(line) if line.column == menu.column => menu = Menu::default(),
            _ if row.is_empty() => menu.gap = true,
            _ if !menu.gap && indent > menu.column => menu.more(row.trim_start()),
            _ => menu.end(&mut found),
        }
    }
    menu.end(&mut found);
    let offered = found.iter().all(|choice: &MenuChoice| keys.contains(&choice.key));
    if offered { found } else { Vec::new() }
}

/// A row that starts a choice: "❯ 1. Yes".
struct Numbered<'a> {
    cursor: bool,
    /// Where the number stands, which is the same for every choice of a menu.
    column: usize,
    number: u32,
    text: &'a str,
}

fn numbered(row: &str) -> Option<Numbered<'_>> {
    let mark = |c: char| c.is_whitespace() || CURSORS.contains(&c);
    let text = row.trim_start_matches(mark);
    let before = &row[..row.len() - text.len()];
    let digits = text.len() - text.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let number = text[..digits].parse().ok()?;
    let text = text[digits..].strip_prefix(['.', ')'])?;
    if !text.starts_with(char::is_whitespace) || text.trim().is_empty() {
        return None;
    }
    Some(Numbered {
        cursor: before.chars().any(|c| CURSORS.contains(&c)),
        column: before.chars().count(),
        number,
        text: text.trim(),
    })
}

/// The menu that is being read.
#[derive(Default)]
struct Menu {
    choices: Vec<MenuChoice>,
    column: usize,
    cursor: bool,
    /// An empty row: the next choice may follow, a line of the last one may not.
    gap: bool,
}

impl Menu {
    fn next(&self) -> u32 {
        self.choices.len() as u32 + 1
    }

    fn begin(&mut self, line: Numbered<'_>) {
        *self = Menu { column: line.column, ..Menu::default() };
        self.add(line);
    }

    fn add(&mut self, line: Numbered<'_>) {
        self.cursor |= line.cursor;
        self.gap = false;
        // A list in columns says more about each choice beside it.
        let (label, detail) = line.text.split_once("  ").unwrap_or((line.text, ""));
        self.choices.push(MenuChoice {
            key: line.number.to_string(),
            label: label.to_owned(),
            detail: detail.trim().to_owned(),
        });
    }

    /// A line under a choice: the rest of its words when they were too long for the screen, else
    /// what is said about it.
    fn more(&mut self, text: &str) {
        let Some(last) = self.choices.last_mut() else { return };
        let ends_open = last.label.ends_with(',')
            || last.label.rsplit(' ').next().is_some_and(|word| OPEN.contains(&word));
        let goes_on = text.starts_with(|c: char| c.is_lowercase() || "(/~`".contains(c));
        let to = if last.detail.is_empty() && (ends_open || goes_on) {
            &mut last.label
        } else {
            &mut last.detail
        };
        // A path that was cut at a slash goes straight on.
        if !to.is_empty() && !to.ends_with('/') {
            to.push(' ');
        }
        to.push_str(text);
    }

    /// Keeps what was read if it is a menu, in place of one further up.
    fn end(&mut self, found: &mut Vec<MenuChoice>) {
        let menu = std::mem::take(self);
        // Numbers without a cursor are a list in somebody's text. Ten choices or more have keys
        // that a phone cannot press.
        if menu.cursor && (2..=9).contains(&menu.choices.len()) {
            *found = menu.choices;
            for choice in found {
                unhint(&mut choice.label);
            }
        }
    }
}

/// The key named at the end of a label says nothing on a button.
fn unhint(label: &mut String) {
    let Some((words, hint)) = label.strip_suffix(')').and_then(|rest| rest.rsplit_once(" ("))
    else {
        return;
    };
    if HINTS.contains(&hint) {
        label.truncate(words.len());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choices(screen: &str) -> Vec<(String, String, String)> {
        let rows: Vec<String> = screen.lines().map(str::to_owned).collect();
        let keys = ["up", "down", "enter", "esc", "1", "2", "3", "4", "5"].map(str::to_owned);
        let found = menu_choices(rows, keys.to_vec());
        found.into_iter().map(|c| (c.key, c.label, c.detail)).collect()
    }

    fn plain(labels: &[&str]) -> Vec<(String, String, String)> {
        let numbered = labels.iter().enumerate();
        numbered.map(|(at, l)| ((at + 1).to_string(), (*l).to_owned(), String::new())).collect()
    }

    // The screens below are as Claude Code, Codex and OpenCode drew them.

    #[test]
    fn reads_a_dialog_of_claude_code() {
        let screen = r"  Teach auto mode about your environment?

  Auto mode works better when it knows your environment.

  ❯ 1. Yes
    2. Not now
    3. Don't show again

  enter to confirm · esc to cancel";
        assert_eq!(choices(screen), plain(&["Yes", "Not now", "Don't show again"]));
    }

    #[test]
    fn keeps_words_in_brackets_that_name_no_key() {
        let screen = r"Autocompact now defaults to 400k tokens

Auto will now compact near 400k tokens instead of 1M.

❯ 1. Apply (all models)
  2. Apply for the current model only
  3. Keep current settings

Enter to confirm · Esc to cancel";
        let labels =
            ["Apply (all models)", "Apply for the current model only", "Keep current settings"];
        assert_eq!(choices(screen), plain(&labels));
        // The question whether to trust a folder has no numbers.
        let trust = r" Trust this folder?
 /home/sam
 ❯ No, exit
   Yes, I trust this folder
 enter to confirm · esc to cancel";
        assert_eq!(choices(trust), []);
    }

    #[test]
    fn reads_an_approval_of_codex_and_leaves_out_the_keys_it_names() {
        let screen = r"  Would you like to run the following command?
  Environment: local
  $ touch a.txt
› 1. Yes, proceed (y)
  2. No, and tell Codex what to do differently (esc)
  Press enter to confirm or esc to cancel";
        let labels = ["Yes, proceed", "No, and tell Codex what to do differently"];
        assert_eq!(choices(screen), plain(&labels));
        let narrow = r"› 1. Yes, proceed (y)
  2. No, and tell Codex what to do
     differently (esc)

  Press enter to confirm";
        assert_eq!(choices(narrow), plain(&labels));
    }

    #[test]
    fn reads_menus_of_codex_at_a_narrow_width() {
        let update = r"  Update available · 0.179.0 → 99.0.0
  Release notes:
  https://github.com/openai/codex/releases/latest
› 1. Update now (runs `npm install -g @openai/
     codex`)
  2. Skip
  3. Skip until next version
  enter continue · esc skip";
        let labels =
            ["Update now (runs `npm install -g @openai/codex`)", "Skip", "Skip until next version"];
        assert_eq!(choices(update), plain(&labels));
        // Two columns, where what is said about a choice wraps under itself.
        let models = r"  Select Model and Effort
  1. GPT-6.3-Astra          Our most capable and
                            intuitive model.
› 2. GPT-6.2-Sol (current)  Fast, go-to model for
                            coding and everyday
                            work.
↓
  enter select · esc back";
        let model =
            |key: &str, label: &str, detail: &str| (key.into(), label.into(), detail.into());
        assert_eq!(
            choices(models),
            [
                model("1", "GPT-6.3-Astra", "Our most capable and intuitive model."),
                model(
                    "2",
                    "GPT-6.2-Sol (current)",
                    "Fast, go-to model for coding and everyday work."
                ),
            ]
        );
    }

    #[test]
    fn keeps_what_stands_under_a_choice_apart_and_sees_past_a_box() {
        let screen = "│ Which one?\n│ ❯ 1. Tabs\n│      Four wide on this screen\n│   2. Spaces\n│";
        assert_eq!(
            choices(screen),
            [
                ("1".into(), "Tabs".into(), "Four wide on this screen".into()),
                ("2".into(), "Spaces".into(), String::new()),
            ]
        );
    }

    #[test]
    fn a_list_that_has_scrolled_gets_no_buttons() {
        let picker = r"   Select model
     4.   Sonnet 5.6    Most efficient
   ❯  5.   Haiku 5.5 ✔    Fastest
     ▸    More models";
        assert_eq!(choices(picker), []);
    }

    #[test]
    fn numbers_without_a_cursor_or_a_key_are_no_menu() {
        assert_eq!(choices("The plan:\n1. Read the client\n2. Add jitter\n"), []);
        assert_eq!(choices("❯ 1. One\n  2. Two\n  4. Four"), []);
        let rows = ["❯ 1. Yes", "  2. No"].map(str::to_owned).to_vec();
        assert_eq!(menu_choices(rows, vec!["1".to_owned()]), []);
        // OpenCode's lists have no numbers.
        assert_eq!(choices("  Themes\n\n  Search\n\n  mercury\n  monokai\n  nord"), []);
    }
}
