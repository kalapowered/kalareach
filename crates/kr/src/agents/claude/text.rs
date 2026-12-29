// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Small things done to text.

/// At most `most` characters, with "…" when something is left out.
pub fn short(text: &str, most: usize) -> String {
    match text.char_indices().nth(most) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

/// The first words of a reply as plain text, for the line under a session's name and a push.
pub fn first_words(reply: &str) -> String {
    let mut lines = reply.lines().map(|line| {
        let line = line.trim().trim_start_matches(['#', '>', '-', '*', ' ']);
        line.replace("**", "").replace('`', "")
    });
    short(&lines.find(|line| !line.is_empty()).unwrap_or_default(), 120)
}

/// The start of a text, at most `most` bytes.
pub fn start_of(text: &str, most: usize) -> String {
    let mut end = text.len().min(most);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

/// The end of a text, at most `most` bytes, and whether something is left out.
pub fn end_of(text: &str, most: usize) -> (String, bool) {
    let mut start = text.len().saturating_sub(most);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    (text[start..].to_owned(), start > 0)
}

pub fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).find(|part| !part.is_empty()).unwrap_or(path)
}

/// "2026-12-29T10:50:33.488Z" as milliseconds since 1970.
pub fn millis(time: &str) -> Option<u64> {
    let part = |from: usize, to: usize| time.get(from..to)?.parse::<i64>().ok();
    let (year, month, day) = (part(0, 4)?, part(5, 7)?, part(8, 10)?);
    let (hour, minute, second) = (part(11, 13)?, part(14, 16)?, part(17, 19)?);
    let thousandths = if time.get(19..20) == Some(".") { part(20, 23)? } else { 0 };
    // Days since 1970, counted in years that start in March so that the leap day comes last.
    let year = if month <= 2 { year - 1 } else { year };
    let in_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let days = 365 * year + year / 4 - year / 100 + year / 400 + in_year - 719_468;
    let seconds = days * 86_400 + hour * 3600 + minute * 60 + second;
    u64::try_from(seconds * 1000 + thousandths).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_words_of_a_reply_are_plain() {
        assert_eq!(first_words("\n## **Done.** I made `a.py`.\nMore."), "Done. I made a.py.");
        assert_eq!(first_words("```\nls\n```"), "ls");
        assert_eq!(first_words(""), "");
    }
}
