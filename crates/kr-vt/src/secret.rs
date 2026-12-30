// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Which words name a secret, and which lines ask for one.

/// What names a secret, which nobody is asked to send as a message.
const SECRETS: [&str; 12] = [
    " password ",
    " passphrase ",
    " pass phrase ",
    " passcode ",
    " pin ",
    " otp ",
    " token ",
    " secret ",
    " api key ",
    " access key ",
    " private key ",
    " verification code ",
];
/// A password in scripts that put no spaces between words.
const UNSPACED: [&str; 5] = ["パスワード", "密码", "密碼", "비밀번호", "암호"];

/// The words of a line, in small letters, each between spaces.
pub fn words(text: &str) -> String {
    let lower = text.to_lowercase();
    let words: Vec<&str> =
        lower.split(|c: char| !c.is_alphanumeric()).filter(|word| !word.is_empty()).collect();
    format!(" {} ", words.join(" "))
}

/// Whether a line names a secret.
pub fn names_secret(text: &str) -> bool {
    let words = words(text);
    SECRETS.iter().any(|secret| words.contains(secret))
        || UNSPACED.iter().any(|secret| words.contains(secret))
}

/// Whether a line reads as a question that a secret answers: it names one and ends as a question
/// does, also with stars behind it that stand for what was typed.
pub fn asks_secret(line: &str) -> bool {
    let line = line.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, '*' | '•'));
    line.ends_with([':', '?', '：', '？']) && names_secret(line)
}

#[cfg(test)]
mod tests {
    use super::asks_secret;

    #[test]
    fn a_question_for_a_secret_is_known() {
        for line in [
            "Password:",
            "[sudo] password for riley: ",
            "riley@build-box's password:",
            "Enter passphrase for key '/home/riley/.ssh/id_ed25519': ",
            "Enter the password for BUILD\\riley:",
            "Password: ****",
            "Verification code:",
            "[sudo] riley のパスワード: ",
            "[sudo] riley 的密码：",
        ] {
            assert!(asks_secret(line), "{line}");
        }
    }

    #[test]
    fn other_lines_are_not() {
        for line in [
            "",
            "riley@build-box:~$ ",
            "riley@build-box:~$ passwd",
            "git commit -m 'Reset a password'",
            "Password changed.",
            "Name:",
            "Continue? [y/N]",
        ] {
            assert!(!asks_secret(line), "{line}");
        }
    }
}
