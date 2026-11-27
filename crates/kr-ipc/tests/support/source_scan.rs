//! Rust source read as tokens, for the programs that scan the product's text and the text of the
//! signal door's recorder program.
//!
//! The reading is the lexer crate's own (`proc_macro2`, the lexer that procedural macros use), and
//! this file lexes nothing by hand. Comments and whitespace are gone; a group is its two brackets
//! and what stands between them; a name, a keyword and a number are each a word (a raw identifier
//! `r#name` is the word `name`, and a number is its source text); a string, byte string, C string,
//! character or byte literal is one literal that holds its decoded value (escapes and line joins
//! read, a raw string as written, no terminating NUL of a C string); a doc comment is the
//! attribute `#[doc = ".."]` that the lexer makes of it. Each token knows the line it stands on, and
//! each word knows the function it stands in.
//!
//! The reading fails closed. A text that does not lex, a leading shebang line or dash line (the
//! compiler skips them and the lexer does not), a group with no visible bracket and a literal that
//! the syntax crate cannot decode into a known kind are each an error of [`read_tokens`], and
//! [`tokens`] panics on it: no error is an empty list or a skipped file. [`in_test_items`] marks the
//! tokens of the items that only a test build compiles; a scan reads them like the others.

use std::path::Path;

use proc_macro2::{Delimiter, Literal, TokenStream, TokenTree};
use syn::ext::IdentExt;

/// What a token is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A name, a keyword or a number (its source text, with a suffix if it has one).
    Word(String),
    /// One other character; a group is its opening and its closing bracket.
    Punct(char),
    /// A string, byte string, C string, character or byte literal, with its decoded value.
    Literal(String),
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

    /// The decoded value, if this token is a literal (the text check reads it; a scan that
    /// includes this file may not).
    #[allow(dead_code)]
    pub fn literal(&self) -> Option<&str> {
        match &self.kind {
            Kind::Literal(value) => Some(value),
            _ => None,
        }
    }
}

/// The error of a text that the lexer does not accept.
pub const NOT_LEXED: &str = "a text that does not lex";
/// The error of a text that begins with a shebang line: the compiler drops it, the lexer does not.
pub const SHEBANG: &str = "a text that begins with a shebang line";
/// The error of a text that begins with a line of dashes: the compiler may read it as a block that
/// it drops, and the lexer does not.
pub const DASH_LINE: &str = "a text that begins with a dash";
/// The error of a group that has no visible bracket, which source text never makes.
pub const INVISIBLE_GROUP: &str = "a group with no visible bracket";
/// The error of a literal that the syntax crate does not decode into a kind that this file knows
/// (the lexer reads `(/*ERROR*/)` as one literal, for instance).
pub const UNKNOWN_LITERAL: &str = "a literal of a kind this reading does not know";

/// The token for a literal: its decoded value for the kinds that hold text, its source text for a
/// number, and an error for any other kind.
fn literal_token(literal: &Literal) -> Result<Kind, &'static str> {
    let bytes_as_text = |bytes: &[u8]| bytes.iter().map(|byte| char::from(*byte)).collect();
    match syn::Lit::new(literal.clone()) {
        syn::Lit::Str(value) => Ok(Kind::Literal(value.value())),
        syn::Lit::ByteStr(value) => Ok(Kind::Literal(bytes_as_text(&value.value()))),
        syn::Lit::CStr(value) => Ok(Kind::Literal(bytes_as_text(value.value().to_bytes()))),
        syn::Lit::Byte(value) => Ok(Kind::Literal(char::from(value.value()).to_string())),
        syn::Lit::Char(value) => Ok(Kind::Literal(value.value().to_string())),
        syn::Lit::Int(_) | syn::Lit::Float(_) => Ok(Kind::Word(literal.to_string())),
        _ => Err(UNKNOWN_LITERAL),
    }
}

/// The tokens of `stream`, groups as their brackets, or the reason that one is refused.
pub fn flatten(stream: TokenStream) -> Result<Vec<Token>, &'static str> {
    let mut found = Vec::new();
    walk(stream, &mut found)?;
    Ok(found)
}

/// Appends the tokens of `stream` to `found`.
fn walk(stream: TokenStream, found: &mut Vec<Token>) -> Result<(), &'static str> {
    for tree in stream {
        match tree {
            TokenTree::Group(group) => {
                let (open, close) = match group.delimiter() {
                    Delimiter::Parenthesis => ('(', ')'),
                    Delimiter::Brace => ('{', '}'),
                    Delimiter::Bracket => ('[', ']'),
                    Delimiter::None => return Err(INVISIBLE_GROUP),
                };
                found.push(Token {
                    kind: Kind::Punct(open),
                    line: group.span_open().start().line,
                });
                walk(group.stream(), found)?;
                found.push(Token {
                    kind: Kind::Punct(close),
                    line: group.span_close().start().line,
                });
            }
            TokenTree::Ident(ident) => found.push(Token {
                kind: Kind::Word(ident.unraw().to_string()),
                line: ident.span().start().line,
            }),
            TokenTree::Punct(punct) => found.push(Token {
                kind: Kind::Punct(punct.as_char()),
                line: punct.span().start().line,
            }),
            TokenTree::Literal(literal) => found.push(Token {
                kind: literal_token(&literal)?,
                line: literal.span().start().line,
            }),
        }
    }
    Ok(())
}

/// Reads `text` as tokens, or says why it will not: see the errors above. The lexer itself may
/// also panic on a text, which fails the case that reads it.
pub fn read_tokens(text: &str) -> Result<Vec<Token>, &'static str> {
    // The lexer drops a byte order mark; the compiler then drops a shebang line, which the lexer
    // reads as tokens, so the checks are made on the text after the mark.
    let body = text.strip_prefix('\u{feff}').unwrap_or(text);
    if body
        .strip_prefix("#!")
        .is_some_and(|after| !after.trim_start().starts_with('['))
    {
        return Err(SHEBANG);
    }
    if body.trim_start().starts_with('-') {
        return Err(DASH_LINE);
    }
    flatten(body.parse().map_err(|_| NOT_LEXED)?)
}

/// The tokens of `text`, the source of the file called `file`; a text that cannot be read fails
/// the case with the file's name and the reason.
pub fn tokens(file: &str, text: &str) -> Vec<Token> {
    read_tokens(text).unwrap_or_else(|reason| panic!("{file} is not read: {reason}"))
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

/// For each token of `all`, whether it stands in an item that only a test build compiles: the
/// attribute `#[cfg(test)]` or `#[cfg(all(test, ..))]`, the attributes after it, and the item that
/// follows, to its closing brace or its semicolon.
pub fn in_test_items(all: &[Token]) -> Vec<bool> {
    let mut marked = vec![false; all.len()];
    let mut at = 0;
    while at < all.len() {
        let opens = all[at].is_punct('#')
            && all.get(at + 1).is_some_and(|token| token.is_punct('['))
            && all.get(at + 2).is_some_and(|token| token.is_word("cfg"))
            && all.get(at + 3).is_some_and(|token| token.is_punct('('));
        let expression_end = if opens { closing(all, at + 3) } else { 0 };
        if !opens || !only_in_test_builds(&all[at + 4..expression_end]) {
            at += 1;
            continue;
        }
        let start = at;
        // The attribute ends at the `]` after the parenthesis.
        at = expression_end + 2;
        // More attributes may stand between this one and the item.
        while all.get(at).is_some_and(|token| token.is_punct('#')) {
            at = closing(all, at + 1) + 1;
        }
        // The item ends at a semicolon, or at the brace that closes its body.
        while at < all.len() {
            if all[at].is_punct(';') {
                at += 1;
                break;
            }
            if all[at].is_punct('{') {
                at = closing(all, at) + 1;
                break;
            }
            at += 1;
        }
        let end = at.min(all.len());
        marked[start..end].fill(true);
    }
    marked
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

/// Every `.rs` file under `directory`, as a path, in a fixed order; a directory or an entry that
/// does not read is an error, so that no file is skipped.
pub fn rust_files(directory: &Path) -> Result<Vec<std::path::PathBuf>, String> {
    let mut found = Vec::new();
    let mut pending = vec![directory.to_path_buf()];
    while let Some(next) = pending.pop() {
        let entries = std::fs::read_dir(&next)
            .map_err(|error| format!("the directory {} does not read: {error}", next.display()))?;
        for entry in entries {
            let path = entry
                .map_err(|error| format!("an entry of {} does not read: {error}", next.display()))?
                .path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                found.push(path);
            }
        }
    }
    found.sort();
    Ok(found)
}
