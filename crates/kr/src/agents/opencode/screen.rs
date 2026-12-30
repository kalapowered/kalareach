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
}
