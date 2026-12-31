// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The question that a reply ends on. The agent has stopped there and waits for the person, but
//! says so only in its words.

/// What can stand behind the sign of a sentence that ends.
const CLOSES: &[char] =
    &[')', ']', '"', '\'', '”', '’', '»', '«', '“', '」', '』', '）', '*', '_', '`'];

/// The signs of Markdown at the start of a line.
const MARKS: &[char] = &['#', '>', '-', '*', '_', '+', ' '];

/// A question that is shorter than this has the sentence before it with it: "Shall I?" says nothing.
const LEAST: usize = 20;

/// Longer than any row in a list.
const MOST: usize = 200;

/// The question that the last line of this text ends with.
pub fn at_the_end(text: &str) -> Option<String> {
    let line = text.lines().rev().map(str::trim).find(|line| !line.is_empty())?;
    let asks = line.trim_end_matches(CLOSES).strip_suffix(['?', '？'])?;
    if !asks.contains(char::is_alphanumeric) {
        return None;
    }
    let line = line[last_sentence(asks)..].trim_start_matches(MARKS).trim_end_matches(['*', '_']);
    let question = line.replace("**", "");
    Some(question[..question.floor_char_boundary(MOST)].to_owned())
}

/// Where the last sentence starts. A row in a list shows the start of what it gets, and what stands
/// before a question can fill all of it.
fn last_sentence(line: &str) -> usize {
    let mut start = 0;
    for (at, sign) in line.char_indices() {
        let behind = &line[at + sign.len_utf8()..];
        let next = match sign {
            '。' | '！' | '？' => behind,
            '!' | '?' | '…' => behind.trim_start_matches(CLOSES),
            '.' if ends(&line[..at]) => behind.trim_start_matches(CLOSES),
            _ => continue,
        };
        let sentence = next.trim_start();
        let apart = matches!(sign, '。' | '！' | '？') || sentence.len() < next.len();
        if apart && !sentence.starts_with(char::is_lowercase) && sentence.chars().count() >= LEAST {
            start = line.len() - sentence.len();
        }
    }
    start
}

/// Whether a full stop behind this ends a sentence, and not "e.g.", "Dr." or the 3 of a list.
fn ends(before: &str) -> bool {
    let word = before.split_whitespace().next_back().unwrap_or_default();
    let word = word.trim_matches(|sign: char| !sign.is_alphanumeric());
    word.chars().count() > 2 && !word.contains('.')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reply_that_ends_on_a_question_asks_it() {
        for (reply, asks) in [
            ("The build is green.\n\nMay the beta start at noon?\n", "May the beta start at noon?"),
            (
                "Everything is uploaded and signed. May the beta start at noon?",
                "May the beta start at noon?",
            ),
            ("**May the beta start at *noon*?**", "May the beta start at *noon*?"),
            ("- Or shall I wait (until Monday?)", "Or shall I wait (until Monday?)"),
            ("I can publish it now. Shall I?", "I can publish it now. Shall I?"),
            (
                "Done!\nShould the shop use e.g. Postgres here?",
                "Should the shop use e.g. Postgres here?",
            ),
            ("Is 1.2 Beta the version that you want?", "Is 1.2 Beta the version that you want?"),
            (
                "已经上传。测试版可以在中午十二点开始向所有人发布吗？",
                "测试版可以在中午十二点开始向所有人发布吗？",
            ),
        ] {
            assert_eq!(at_the_end(reply).as_deref(), Some(asks), "{reply}");
        }
        for reply in [
            "",
            "???",
            "May I?\nI went ahead: all tests pass.",
            "What it does:\n```\nls ?\n```",
            "Why was it red? The clock was wrong.",
        ] {
            assert_eq!(at_the_end(reply), None, "{reply}");
        }
        assert_eq!(at_the_end(&format!("{}?", "é".repeat(300))).unwrap().len(), MOST);
    }
}
