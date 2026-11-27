//! Rust source read as words, for the programs that scan the product's text.
//!
//! The reading is lexical. Comments are dropped, the contents of a literal are dropped (a literal
//! stays as one token), and a word is a run of letters, digits and underscores; a raw identifier
//! (`r#name`) is the word `name`. Each token knows
//! the line it stands on, and each word knows the function it stands in.

use std::path::Path;

/// What a token is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A name, a keyword or a number, with a suffix if it has one.
    Word(String),
    /// One other character.
    Punct(char),
    /// A string, byte string, character or byte literal, without its contents.
    Literal,
}

/// A token and the line it stands on.
#[derive(Clone, Debug)]
pub struct Token {
    pub kind: Kind,
    pub line: usize,
}

impl Token {
    /// Whether this token is the word `word`.
    pub fn is_word(&self, word: &str) -> bool {
        matches!(&self.kind, Kind::Word(found) if found == word)
    }

    /// Whether this token is the character `punct`.
    pub fn is_punct(&self, punct: char) -> bool {
        self.kind == Kind::Punct(punct)
    }

    /// The word, if this token is one.
    pub fn word(&self) -> Option<&str> {
        match &self.kind {
            Kind::Word(word) => Some(word),
            _ => None,
        }
    }
}

/// The index just after the closing quote of a string whose body begins at `at`, closed by a quote
/// and `hashes` marks, with escapes read unless the string is raw.
fn past_string(chars: &[char], mut at: usize, hashes: usize, raw: bool, line: &mut usize) -> usize {
    while at < chars.len() {
        match chars[at] {
            '\n' => *line += 1,
            '\\' if !raw => {
                at += 1;
                if chars.get(at) == Some(&'\n') {
                    *line += 1;
                }
            }
            '"' if (1..=hashes).all(|mark| chars.get(at + mark) == Some(&'#')) => {
                return at + 1 + hashes;
            }
            _ => {}
        }
        at += 1;
    }
    at
}

/// Where a string literal that begins at `at` has its body, as the index after the opening quote,
/// the number of marks, and whether it is raw. A string begins with `"`, `b"`, `r"`, `r#"`, `br"`
/// or `br#"`.
fn string_start(chars: &[char], at: usize) -> Option<(usize, usize, bool)> {
    let mut next = at;
    if chars.get(next) == Some(&'b') {
        next += 1;
    }
    let raw = chars.get(next) == Some(&'r');
    if raw {
        next += 1;
    }
    let mut hashes = 0;
    while raw && chars.get(next) == Some(&'#') {
        hashes += 1;
        next += 1;
    }
    (chars.get(next) == Some(&'"')).then_some((next + 1, hashes, raw))
}

/// Splits `text` into tokens, dropping comments and whitespace.
pub fn tokens(text: &str) -> Vec<Token> {
    let chars: Vec<char> = text.chars().collect();
    let mut found = Vec::new();
    let mut at = 0;
    let mut line = 1;
    while at < chars.len() {
        let c = chars[at];
        let next = chars.get(at + 1).copied();
        let after_word = at > 0 && (chars[at - 1].is_alphanumeric() || chars[at - 1] == '_');
        if c == '\n' {
            line += 1;
            at += 1;
        } else if c.is_whitespace() {
            at += 1;
        } else if c == '/' && next == Some('/') {
            while at < chars.len() && chars[at] != '\n' {
                at += 1;
            }
        } else if c == '/' && next == Some('*') {
            let mut depth = 1;
            at += 2;
            while at < chars.len() && depth > 0 {
                match (chars[at], chars.get(at + 1)) {
                    ('/', Some('*')) => {
                        depth += 1;
                        at += 2;
                    }
                    ('*', Some('/')) => {
                        depth -= 1;
                        at += 2;
                    }
                    (other, _) => {
                        if other == '\n' {
                            line += 1;
                        }
                        at += 1;
                    }
                }
            }
        } else if let Some((body, hashes, raw)) = string_start(&chars, at).filter(|_| !after_word) {
            let start = line;
            at = past_string(&chars, body, hashes, raw, &mut line);
            found.push(Token {
                kind: Kind::Literal,
                line: start,
            });
        } else if c == '\'' {
            // A character literal is `'x'` or `'\..'`; anything else is a lifetime, whose name is
            // read as the word that follows.
            let closes = if next == Some('\\') {
                chars[at + 2..].iter().position(|&mark| mark == '\'')
            } else {
                (chars.get(at + 2) == Some(&'\'')).then_some(0)
            };
            if let Some(offset) = closes {
                let end = if next == Some('\\') {
                    at + 2 + offset
                } else {
                    at + 2
                };
                found.push(Token {
                    kind: Kind::Literal,
                    line,
                });
                at = end + 1;
            } else {
                at += 1;
            }
        } else if c.is_alphanumeric() || c == '_' {
            let start = at;
            while at < chars.len() && (chars[at].is_alphanumeric() || chars[at] == '_') {
                at += 1;
            }
            let word: String = chars[start..at].iter().collect();
            let raw_name = word == "r"
                && chars.get(at) == Some(&'#')
                && chars
                    .get(at + 1)
                    .is_some_and(|next| next.is_alphabetic() || *next == '_');
            if raw_name {
                at += 1;
                let named = at;
                while at < chars.len() && (chars[at].is_alphanumeric() || chars[at] == '_') {
                    at += 1;
                }
                found.push(Token {
                    kind: Kind::Word(chars[named..at].iter().collect()),
                    line,
                });
            } else {
                found.push(Token {
                    kind: Kind::Word(word),
                    line,
                });
            }
        } else {
            found.push(Token {
                kind: Kind::Punct(c),
                line,
            });
            at += 1;
        }
    }
    found
}

/// The index of the token that closes the bracket that `tokens[open]` opens, or the end.
pub fn closing(tokens: &[Token], open: usize) -> usize {
    let mut depth = 0_usize;
    for (at, token) in tokens.iter().enumerate().skip(open) {
        match token.kind {
            Kind::Punct('(' | '[' | '{') => depth += 1,
            Kind::Punct(')' | ']' | '}') => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return at;
                }
            }
            _ => {}
        }
    }
    tokens.len()
}

/// Whether the expression of a `cfg` attribute is true only in a test build: `test`, or `all(..)`
/// with `test` among its members.
fn only_in_test_builds(expression: &[Token]) -> bool {
    match expression {
        [only] => only.is_word("test"),
        [head, open, inner @ .., close]
            if head.is_word("all") && open.is_punct('(') && close.is_punct(')') =>
        {
            let mut members: Vec<Vec<&Token>> = vec![Vec::new()];
            let mut depth = 0_usize;
            for token in inner {
                match token.kind {
                    Kind::Punct('(' | '[' | '{') => depth += 1,
                    Kind::Punct(')' | ']' | '}') => depth = depth.saturating_sub(1),
                    Kind::Punct(',') if depth == 0 => {
                        members.push(Vec::new());
                        continue;
                    }
                    _ => {}
                }
                if let Some(last) = members.last_mut() {
                    last.push(token);
                }
            }
            members
                .iter()
                .any(|member| matches!(member.as_slice(), [one] if one.is_word("test")))
        }
        _ => false,
    }
}

/// The tokens of `text` without the items that only a test build compiles: each item after an
/// attribute `#[cfg(test)]` or `#[cfg(all(test, ..))]`, to its closing brace or its semicolon.
pub fn product_tokens(text: &str) -> Vec<Token> {
    let all = tokens(text);
    let mut kept = Vec::new();
    let mut at = 0;
    while at < all.len() {
        let opens = all[at].is_punct('#')
            && all.get(at + 1).is_some_and(|token| token.is_punct('['))
            && all.get(at + 2).is_some_and(|token| token.is_word("cfg"))
            && all.get(at + 3).is_some_and(|token| token.is_punct('('));
        let expression_end = if opens { closing(&all, at + 3) } else { 0 };
        if !opens || !only_in_test_builds(&all[at + 4..expression_end]) {
            kept.push(all[at].clone());
            at += 1;
            continue;
        }
        // The attribute ends at the `]` after the parenthesis.
        at = expression_end + 2;
        // More attributes may stand between this one and the item.
        while all.get(at).is_some_and(|token| token.is_punct('#')) {
            at = closing(&all, at + 1) + 1;
        }
        // The item ends at a semicolon, or at the brace that closes its body.
        while at < all.len() {
            if all[at].is_punct(';') {
                at += 1;
                break;
            }
            if all[at].is_punct('{') {
                at = closing(&all, at) + 1;
                break;
            }
            at += 1;
        }
    }
    kept
}

/// For each token, the name of the function whose body it stands in, or none.
pub fn functions(tokens: &[Token]) -> Vec<Option<String>> {
    let mut stack: Vec<(usize, String)> = Vec::new();
    let mut pending: Option<String> = None;
    let mut depth = 0_usize;
    // The brackets open since the function's name: a semicolon inside them, as in `[u8; 4]`, does
    // not end the signature.
    let mut open = 0_usize;
    let mut named = Vec::with_capacity(tokens.len());
    for (at, token) in tokens.iter().enumerate() {
        if let Some(name) = tokens
            .get(at + 1)
            .and_then(Token::word)
            .filter(|_| token.is_word("fn"))
        {
            pending = Some(name.to_owned());
            open = 0;
        }
        if token.is_punct('(') || token.is_punct('[') {
            open += 1;
        }
        if token.is_punct(')') || token.is_punct(']') {
            open = open.saturating_sub(1);
        }
        // A signature that ends in a semicolon has no body, as a trait's declaration.
        if token.is_punct(';') && open == 0 {
            pending = None;
        }
        if token.is_punct('{') {
            depth += 1;
            if let Some(name) = pending.take() {
                stack.push((depth, name));
            }
        }
        named.push(stack.last().map(|(_, name)| name.clone()));
        if token.is_punct('}') {
            if stack.last().is_some_and(|(open, _)| *open == depth) {
                stack.pop();
            }
            depth = depth.saturating_sub(1);
        }
    }
    named
}

/// Every `.rs` file under `directory`, as a path, in a fixed order.
pub fn rust_files(directory: &Path) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![directory.to_path_buf()];
    while let Some(next) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&next) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}
