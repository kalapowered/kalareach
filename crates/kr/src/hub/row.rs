// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a row in the list of sessions says of the command that runs: what it is, and below that only
//! what the first line leaves out.

/// As much of a command as the first line holds.
const MOST: usize = 40;

/// The command, or its first whole words. A path that is too long for that goes by its last part.
pub fn title(command: &str) -> String {
    let command = command.trim();
    let Some((end, next)) = command.char_indices().nth(MOST) else { return command.to_owned() };
    let head = &command[..end];
    let words = if next.is_whitespace() { Some(end) } else { head.rfind(char::is_whitespace) };
    match (words, program(command)) {
        (Some(end), _) => head[..end].trim_end().to_owned(),
        (None, name) if !name.is_empty() && name.chars().nth(MOST).is_none() => name.to_owned(),
        _ => format!("{head}…"),
    }
}

/// The line without what the title says already.
pub fn rest<'a>(title: &str, line: &'a str) -> &'a str {
    let whole = line.trim();
    let named = || {
        let after = &whole[first(whole).len()..];
        program(whole).eq_ignore_ascii_case(title).then_some(after)
    };
    match whole.strip_prefix(title).or_else(named) {
        Some(rest) if rest.is_empty() || rest.starts_with(char::is_whitespace) => rest.trim_start(),
        _ => line,
    }
}

fn first(command: &str) -> &str {
    command.split_whitespace().next().unwrap_or_default()
}

/// The name of the program that a command starts with, without its folders.
fn program(command: &str) -> &str {
    first(command).rsplit(['/', '\\']).next().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_row_says_nothing_twice() {
        let path = "/Users/riley/projects/shop/frontend/tools/serve";
        for (command, says, below) in [
            ("make", "make", ""),
            ("python3 -m http.server 4000", "python3 -m http.server 4000", ""),
            (
                "python3 manage.py runserver 0.0.0.0:8000 --settings=shop.local",
                "python3 manage.py runserver 0.0.0.0:8000",
                "--settings=shop.local",
            ),
            (
                &format!("python3 {path}.py --port 4000"),
                "python3",
                &format!("{path}.py --port 4000"),
            ),
            (&format!("{path} --port 4000"), "serve", "--port 4000"),
            (path, "serve", ""),
        ] {
            assert_eq!((title(command).as_str(), rest(&title(command), command)), (says, below));
        }
        let long = "é".repeat(50);
        assert_eq!((title(&long).chars().count(), rest(&title(&long), &long)), (41, long.as_str()));
        // A program that has a name.
        assert_eq!(rest("nano", "/usr/bin/nano notes.md"), "notes.md");
        assert_eq!(rest("SSH", "ssh studio.example"), "studio.example");
        assert_eq!(rest("Python", "python3 -m http.server"), "python3 -m http.server");
    }
}
