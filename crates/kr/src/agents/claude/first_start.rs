// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a phone's card shows of the screens before Claude Code's first conversation. Their pictures
//! say nothing on a phone and push what does out of sight, and the sign-in address is printed in
//! pieces, of which a tap opens only the first. Nothing with words is left out.

use super::screen;

fn greeting(row: &str) -> bool {
    row.trim_start().starts_with("Welcome to Claude Code")
}

/// True where the greeting of a first start still stands, also below what the shell had printed.
pub fn greets(rows: &[String]) -> bool {
    rows.iter().any(|row| greeting(row))
}

/// The rows of a card: without the pictures of a first start and the sample of a theme, and with an
/// address that `link` leads to on one row, where the rows spell it out.
pub fn card(rows: &[String], link: Option<&str>) -> Vec<String> {
    let mut rows = rows.to_vec();
    let theme = screen::theme(&rows);
    if theme || greets(&rows) {
        // The greeting may have scrolled off, with its picture still on top of the screen.
        let top = rows.iter().position(|row| greeting(row)).map_or(0, |at| at + 1);
        let wordless = rows[top..].iter().take_while(|row| !row.contains(char::is_alphanumeric));
        let end = top + wordless.count();
        let block = |c| ('\u{2580}'..='\u{259f}').contains(&c);
        // A card without a row doesn't come up, so a screen that is all picture keeps it.
        if end < rows.len() && rows[top..end].iter().any(|row| row.contains(block)) {
            rows.splice(top..end, (top > 0).then(String::new));
        }
    }
    // The sample stands between two dashed rules, the last two: an older copy of the question may
    // stand above. Without it and the empty rows around it, a card has the whole list in view.
    let dashed = |row: &String| row.trim_start().starts_with("\u{254c}\u{254c}\u{254c}\u{254c}");
    let drawn = |row: &String| !row.trim().is_empty();
    if theme
        && let Some(last) = rows.iter().rposition(dashed)
        && let Some(first) = rows[..last].iter().rposition(dashed)
    {
        let from = rows[..first].iter().rposition(drawn).map_or(0, |at| at + 1);
        let to = rows[last + 1..].iter().position(drawn).map_or(rows.len(), |at| last + 1 + at);
        rows.drain(from..to);
    }
    if let Some(link) = link {
        join(&mut rows, link);
    }
    rows
}

/// Puts on one row an address that is printed in pieces. Only rows that spell out `link` to its end
/// are joined, so no other text can go with them.
fn join(rows: &mut Vec<String>, link: &str) {
    for from in 0..rows.len() {
        let mut said = String::new();
        for to in from..rows.len() {
            let piece = rows[to].trim();
            said.push_str(piece);
            if piece.is_empty() || !link.starts_with(&said) {
                break;
            }
            if said == link {
                rows.splice(from..=to, [format!(" {link}")]);
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(text: &str) -> Vec<String> {
        text.lines().map(str::to_owned).collect()
    }

    #[test]
    fn a_card_has_no_pictures_and_the_whole_address() {
        // As 32 rows show the question about the theme: the greeting has scrolled off.
        let theme = rows(
            "  *  \u{2588}\u{2588}\u{2593}\n\u{2026}\u{2588} \u{2588}\u{2026}\n\n Choose the text style\n\
             \u{254c}\u{254c}\u{254c}\u{254c}\n old\n\u{254c}\u{254c}\u{254c}\u{254c}\n\n Choose the text style\n\
             \u{276f} Auto\n\u{254c}\u{254c}\u{254c}\u{254c}\n 1  function greet() {\n\u{254c}\u{254c}\u{254c}\u{254c}\n\n \
             enter to continue",
        );
        let shown = " Choose the text style\n\u{254c}\u{254c}\u{254c}\u{254c}\n old\n\u{254c}\u{254c}\u{254c}\u{254c}\n\n\
                     \x20Choose the text style\n\u{276f} Auto\n enter to continue";
        assert_eq!(card(&theme, None), rows(shown));

        // A taller terminal keeps the shell's row above the greeting.
        let started = rows(
            "$ claude\nWelcome to Claude Code v2.1.358\n\u{2026}\u{2026}\n  \u{2588}\u{2593}\n\n \
             https://example.org/other\n https://claude.ai/oauth/authorize?z-ab\n cdef\nWARNING",
        );
        let whole = "https://claude.ai/oauth/authorize?z-abcdef";
        let shown = format!(
            "$ claude\nWelcome to Claude Code v2.1.358\n\n https://example.org/other\n {whole}\nWARNING"
        );
        assert_eq!(card(&started, Some(whole)), rows(&shown));

        // What only looks like the question about the theme keeps what it shows.
        let file = rows(
            " Create file Choose the text style.md\n\u{254c}\u{254c}\u{254c}\u{254c}\n Usage credits\n\
             \u{254c}\u{254c}\u{254c}\u{254c}\n Esc to cancel",
        );
        assert_eq!(card(&file, None), file);
    }
}
