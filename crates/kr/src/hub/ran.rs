// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What an idle shell ran last, as a list of sessions may show it. It tells shells apart.

/// About as much as a row on a phone holds.
const MOST: usize = 60;

/// The words that name what mustn't be read over somebody's shoulder.
const SECRET: &[&str] = &["password", "token", "secret", "key"];

/// The command on one line, or nothing for one that isn't to be shown.
pub fn shown(command: &str) -> String {
    // A space in front is how a person keeps a command to themselves in a shell's history.
    if command.starts_with([' ', '\t']) || command.split_whitespace().any(secret) {
        return String::new();
    }
    let mut lines = command.trim_end().lines();
    let first = lines.next().unwrap_or_default().replace('\t', " ");
    let cut = first.char_indices().nth(MOST);
    match cut {
        Some((end, _)) => format!("{}…", &first[..end]),
        None if lines.next().is_some() => format!("{first}…"),
        None => first,
    }
}

/// Leaving a shell inside the shell says nothing about what was done there.
pub fn leaves(command: &str) -> bool {
    matches!(command.trim(), "exit" | "logout")
}

/// Whether this word of a command gives a secret away, or says that the next one does.
fn secret(word: &str) -> bool {
    let word = word.to_lowercase();
    let names = |what: &[&str]| what.iter().any(|name| word.contains(name));
    let set = word.contains('=') && names(SECRET);
    let option =
        word.starts_with('-') && names(&["password", "token", "secret", "apikey", "api-key"]);
    let header = word.contains("authorization:") || word == "bearer";
    // A name and a password in an address: https://riley:hunter2@host
    let address = word
        .split_once("://")
        .and_then(|(_, rest)| rest.split('/').next()?.rsplit_once('@'))
        .is_some_and(|(who, _)| who.contains(':'));
    set || option || header || address
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_or_a_private_command_is_not_shown() {
        for hidden in [
            " git status",
            "export API_KEY=abc",
            "PGPASSWORD=x psql",
            "kubectl --token abc get pods",
            "curl -H 'Authorization: Bearer abc' https://example.com",
            "git clone https://riley:hunter2@example.com/shop.git",
            "set -e\nexport TOKEN=abc",
        ] {
            assert_eq!(shown(hidden), "", "{hidden}");
        }
        assert_eq!(shown("git log --author=riley"), "git log --author=riley");
        assert_eq!(shown("cat ~/.ssh/id_ed25519.pub"), "cat ~/.ssh/id_ed25519.pub");
        assert_eq!(shown("for x in *\ndo echo $x\ndone"), "for x in *…");
        assert_eq!(shown(&"a".repeat(80)).chars().count(), 61);
    }
}
