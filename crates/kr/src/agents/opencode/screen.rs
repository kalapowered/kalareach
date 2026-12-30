// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What OpenCode's screen shows: whether it takes a message now, or waits for something else.

use crate::term::View;

/// What the terminal showed last.
#[derive(Clone, Default, PartialEq)]
pub struct Seen {
    pub rows: Vec<String>,
    /// Row and column, while the cursor shows.
    pub cursor: Option<(usize, usize)>,
    pub app_cursor: bool,
    /// OpenCode's own screen is up, and not what was printed before it.
    pub full_screen: bool,
}

impl Seen {
    pub fn of(view: &View) -> Seen {
        let (row, column) = view.cursor();
        Seen {
            rows: view.text_rows(),
            cursor: view.cursor_shown().then_some((usize::from(row), usize::from(column))),
            app_cursor: view.app_cursor(),
            full_screen: view.full_screen(),
        }
    }

    /// Whether the cursor stands in the box that takes a message: OpenCode draws a bar at its left
    /// and closes it underneath with "╹▀▀▀", which a dialog on top of it cuts.
    pub fn takes_a_message(&self) -> bool {
        let Some((row, column)) = self.cursor else { return false };
        let Some(line) = self.rows.get(row) else { return false };
        let Some(bar) = line.chars().take(column).position(|c| c == '┃') else { return false };
        for below in &self.rows[row + 1..] {
            match below.chars().nth(bar) {
                Some('┃') => {}
                Some('╹') => return below.chars().take(column).skip(bar + 1).all(|c| c == '▀'),
                _ => return false,
            }
        }
        false
    }
}

/// The lines of the dialog in which OpenCode, of either version, waits for the person: a question,
/// or a request for permission. For one that nothing of ours follows, this is all that says so.
/// `cursor`: whether one shows.
pub fn dialog(rows: &[String], cursor: bool) -> Option<Vec<String>> {
    let barred = |row: &String| row.trim_start().starts_with('┃');
    // At the bottom of the screen, where at most a line of status stands under it.
    let end = rows.iter().rposition(barred)?;
    if rows[end + 1..].iter().filter(|row| !row.trim().is_empty()).count() > 1 {
        return None;
    }
    let start = rows[..end].iter().rposition(|row| !barred(row)).map_or(0, |at| at + 1);
    let lines: Vec<String> = rows[start..=end]
        .iter()
        .map(|row| row.trim_start().trim_start_matches('┃').trim_end().to_owned())
        .collect();
    let squashed: Vec<String> =
        lines.iter().map(|line| line.split_whitespace().collect()).collect();
    // A request for permission is headed "△", also where it asks why it is refused, in a box to
    // type in.
    let headed = squashed.iter().any(|words| words.starts_with('△'));
    // A list of choices ends with how to pick one, which a narrow screen cuts short, and the last
    // look over several answers with how to send them. None of these takes typing.
    let picks = squashed.iter().any(|words| {
        ["↑↓select", "selectenter", "entersubmit"].iter().any(|how| words.contains(how))
    });
    (headed || picks && !cursor).then_some(lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(screen: &str, cursor: Option<(usize, usize)>) -> Seen {
        let rows = screen.lines().map(str::to_owned).collect();
        Seen { rows, cursor, ..Seen::default() }
    }

    // As OpenCode 2.7 draws them, on 100 columns.
    #[test]
    fn knows_its_message_box_from_a_dialog() {
        let start = "
              ┃
              ┃  Ask anything… \"Fix a TODO in the codebase\"
              ┃
              ┃  Build · DeepSeek V4.1 Flash Free OpenCode
              ╹▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀
               /tmp/w                       shift+tab agents  ctrl+p commands";
        assert!(seen(start, Some((2, 17))).takes_a_message());
        let help = "
                        Help                                         esc/enter
                        Press ctrl+p to see all available actions
              ┃  Ask anything… \"Fix a TODO in the codebase\"
              ╹▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀";
        assert!(!seen(help, None).takes_a_message());
        // A list to pick from, on a screen so low that it lies over the box.
        let themes = "
                        Search themes                                    esc
              ┃         mercury
              ┃  Ask    monokai
              ┃         nord
              ╹▀▀▀▀▀▀    one-dark                                          ▀▀▀▀▀▀▀▀";
        assert!(!seen(themes, Some((1, 24))).takes_a_message());
        assert!(!seen(themes, Some((3, 24))).takes_a_message());
    }

    // As OpenCode 1.19 draws them, on 100 and on 44 columns.
    #[test]
    fn knows_the_dialogs_of_version_1() {
        let rows = |text: &str| text.lines().map(str::to_owned).collect::<Vec<_>>();
        let permission = "
     ▣  Build · asks
  ┃
  ┃  △ Permission required
  ┃    # Shell command
  ┃
  ┃  $ echo hi
  ┃
  ┃   Allow once   Allow always   Reject
  ┃
  ┃  ctrl+f fullscreen  ⇆ select  enter conf
  ┃";
        let shown = dialog(&rows(permission), false).unwrap();
        assert!(
            shown.contains(&"  $ echo hi".to_owned()) && !shown.iter().any(|l| l.contains('▣'))
        );
        let question = "
     ▣  Build · asks
  ┃
  ┃  Which fruit?
  ┃
  ┃  1. Pear
  ┃  2. Apple
  ┃
  ┃  ↑↓ select  enter submit  esc dismiss
  ┃";
        assert!(dialog(&rows(question), false).is_some());
        // With a cursor it is what the person types, which may read like one.
        assert_eq!(dialog(&rows(question), true), None);
        let narrow = "
  ┃  Which fruit?
  ┃  1. Pear
  ┃  ↑↓ select  ente
  ┃";
        assert!(dialog(&rows(narrow), false).is_some());
        let why = "
  ┃  △ Reject permission
  ┃  Tell OpenCode what to do differently
  ┃
  ┃  enter confirm  esc cancel
  ┃";
        assert!(dialog(&rows(why), true).is_some());
        let review = "
  ┃   Fruit   Colour   Confirm
  ┃
  ┃  Review
  ┃  Fruit: Pear
  ┃
  ┃  ⇆ tab  enter submit  esc dismiss
  ┃";
        assert!(dialog(&rows(review), false).is_some());
        let box_ = "
  ┃  △ Permission required, said the person
  ┃
  ┃  Build · asks mock
  ╹▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀
   /tmp/work                  ctrl+p commands";
        assert_eq!(dialog(&rows(box_), true), None);
    }
}
