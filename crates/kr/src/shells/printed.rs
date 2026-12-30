// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What shells print: their aliases, and what they say of a line.

use super::{Alias, Answers, Words};
use std::collections::HashMap;

/// These names with how often each begins a command among the lines of the history.
pub fn aliases<'a>(
    shell: &dyn Answers,
    defined: impl Iterator<Item = (String, String)>,
    history: impl Iterator<Item = &'a str>,
) -> Vec<Alias> {
    let defined: HashMap<String, String> = defined.collect();
    let mut used: HashMap<&str, u32> = HashMap::new();
    for line in history {
        for word in shell.split(line).commands.iter().filter_map(Words::name) {
            if let Some((name, _)) = defined.get_key_value(word) {
                *used.entry(name).or_insert(0) += 1;
            }
        }
    }
    let alias = |(name, means): (&String, &String)| Alias {
        name: name.clone(),
        means: means.clone(),
        used: used.get(name.as_str()).copied().unwrap_or(0),
        starts: shell.split(means),
    };
    defined.iter().map(alias).collect()
}

/// What the shell of this name said last, as in "bash: syntax error near unexpected token `)'". A
/// login shell signs with a "-" before its name.
pub fn said(kind: &str, printed: &str) -> Option<String> {
    let says = format!("{kind}: ");
    let mut rows = printed.lines().rev();
    let why = rows.find_map(|row| row.trim_start_matches('-').strip_prefix(&says))?.trim();
    (!why.is_empty()).then(|| why.to_owned())
}

/// Names and what they stand for, each ended by a zero byte.
pub fn pairs(printed: &str) -> impl Iterator<Item = (String, String)> {
    let mut parts = printed.split('\0').map(str::to_owned);
    std::iter::from_fn(move || Some((parts.next()?, parts.next()?)))
}

/// The words without their quotes.
pub fn words(text: &str, fish: bool) -> Vec<String> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some(end) if c == end => quote = None,
            // In double quotes, and in the single quotes of fish, `\` keeps the quote and itself.
            Some(end) if c == '\\' && (end == '"' || fish) => {
                let next = chars.next_if(|&next| next == end || next == '\\' || next == '$');
                word.get_or_insert_default().push(next.unwrap_or(c));
            }
            Some(_) => word.get_or_insert_default().push(c),
            None if c == '\'' || c == '"' => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            None if c == '\\' => {
                if let Some(next) = chars.next().filter(|&next| next != '\n') {
                    word.get_or_insert_default().push(next);
                }
            }
            None if c.is_whitespace() => words.extend(word.take()),
            None => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    words
}
