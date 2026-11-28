//! Rust source read as tokens and as a tree, for the programs that scan the product's text and the
//! text of the signal door's recorder program.
//!
//! The reading is the lexer crate's own (`proc_macro2`, the lexer that procedural macros use) and the
//! syntax crate's (`syn`), and this file lexes and parses nothing by hand. Comments and whitespace
//! are gone; a group is its two brackets and what stands between them; a name, a keyword and a
//! number are each a word (a raw identifier `r#name` is the word `name`, and a number is its source
//! text); a string, byte string, C string, character or byte literal is one literal that holds its
//! decoded value (escapes and line joins read, a raw string as written, no terminating NUL of a C
//! string); a doc comment is the attribute `#[doc = ".."]` that the lexer makes of it. Each token
//! knows the line and the column it stands on, and each word knows the function it stands in.
//!
//! [`read_file`] lexes a text once and reads it twice: the tokens, and the tree that `syn` makes of
//! the same stream, so the spans of the tree are the spans of the tokens. From the tree it takes
//! which tokens stand in code that only a test build compiles, and the module declarations. The
//! tree decides that by the OWNER of a `#[cfg(test)]` attribute: an item, or a member of an impl or
//! a trait, that carries the attribute is test code from its first token to its last; a file or an
//! inline module that carries it as an inner attribute is test code as a whole. An attribute on a
//! field, a variant, a parameter, an argument, a pattern, a match arm, a statement or an expression
//! marks nothing, and its text counts as product code. Where this file cannot know, the code is
//! product code; where it cannot read a form, the reading fails by the file's name.
//!
//! The reading fails closed. A text that does not lex, a leading shebang line or dash line (the
//! compiler skips them and the lexer does not), a group with no visible bracket, a literal that the
//! syntax crate cannot decode into a known kind and a text that does not parse as a Rust file are
//! each an error, and [`parsed`] panics on it: no error is an empty list or a skipped file.

use std::path::Path;

use proc_macro2::{Delimiter, LineColumn, Literal, TokenStream, TokenTree};
use syn::ext::IdentExt;
use syn::spanned::Spanned;
use syn::visit::Visit;
use syn::{AttrStyle, Attribute, Expr, ImplItem, Item, Lit, MacroDelimiter, Meta, TraitItem};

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

/// A token and the line and the column it stands on.
#[derive(Clone, Debug)]
pub struct Token {
    pub kind: Kind,
    pub line: usize,
    pub column: usize,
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
/// The start of the error of a text that lexes and does not parse as a Rust file.
#[allow(dead_code)]
pub const NOT_PARSED: &str = "a text that does not parse as a Rust file";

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
                let start = group.span_open().start();
                found.push(Token {
                    kind: Kind::Punct(open),
                    line: start.line,
                    column: start.column,
                });
                walk(group.stream(), found)?;
                let end = group.span_close().start();
                found.push(Token {
                    kind: Kind::Punct(close),
                    line: end.line,
                    column: end.column,
                });
            }
            TokenTree::Ident(ident) => {
                let start = ident.span().start();
                found.push(Token {
                    kind: Kind::Word(ident.unraw().to_string()),
                    line: start.line,
                    column: start.column,
                });
            }
            TokenTree::Punct(punct) => {
                let start = punct.span().start();
                found.push(Token {
                    kind: Kind::Punct(punct.as_char()),
                    line: start.line,
                    column: start.column,
                });
            }
            TokenTree::Literal(literal) => {
                let start = literal.span().start();
                found.push(Token {
                    kind: literal_token(&literal)?,
                    line: start.line,
                    column: start.column,
                });
            }
        }
    }
    Ok(())
}

/// Whether the compiler's lexer reads `character` as white space: the Unicode `Pattern_White_Space`
/// set, which is not the set of `char::is_whitespace` (a no-break space is none, a left-to-right
/// mark and a right-to-left mark are).
fn is_white_space(character: char) -> bool {
    matches!(
        character,
        '\u{9}'..='\u{d}' | ' ' | '\u{85}' | '\u{200e}' | '\u{200f}' | '\u{2028}' | '\u{2029}'
    )
}

/// The stream of `text`, or the reason that it is not read. The lexer drops a byte order mark; the
/// compiler then drops a shebang line, which the lexer reads as tokens, so the checks are made on
/// the text after the mark, with the compiler's white space.
fn lex(text: &str) -> Result<TokenStream, &'static str> {
    let body = text.strip_prefix('\u{feff}').unwrap_or(text);
    if body
        .strip_prefix("#!")
        .is_some_and(|after| !after.trim_start_matches(is_white_space).starts_with('['))
    {
        return Err(SHEBANG);
    }
    if body.trim_start_matches(is_white_space).starts_with('-') {
        return Err(DASH_LINE);
    }
    body.parse().map_err(|_| NOT_LEXED)
}

/// Reads `text` as tokens, or says why it will not: see the errors above. The lexer itself may
/// also panic on a text, which fails the case that reads it. A text that is a fragment of a file
/// (no item, no parse) is read this way; a scan that includes this file may not use it.
#[allow(dead_code)]
pub fn read_tokens(text: &str) -> Result<Vec<Token>, &'static str> {
    flatten(lex(text)?)
}

/// A line and a column, as the lexer counts them.
type Place = (usize, usize);

fn place_of(position: LineColumn) -> Place {
    (position.line, position.column)
}

/// A module declaration `mod name;`, with no body, of a file.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModDecl {
    /// The module's name (a raw identifier without its prefix).
    pub name: String,
    /// The literal of the `path` attribute that stands on it and is exactly `path = ".."`, when
    /// the attribute stands outside every inline module and every block.
    pub path: Option<String>,
    /// The names of the inline modules around the declaration, outermost first.
    pub nested: Vec<String>,
    /// Whether the declaration stands inside a block (a function body, a closure).
    pub in_block: bool,
    /// The line of the `mod` keyword.
    pub line: usize,
    /// Whether the declaration stands in code that only a test build compiles.
    pub in_test: bool,
}

/// What [`read_file`] reads of a file.
#[allow(dead_code)]
#[derive(Debug)]
pub struct Reading {
    /// The tokens of the file.
    pub tokens: Vec<Token>,
    /// For each token, whether it stands in code that only a test build compiles.
    pub in_test: Vec<bool>,
    /// Each module declaration with no body.
    pub modules: Vec<ModDecl>,
    /// How many attributes `path` (and conditional attributes that name `path`) the file holds.
    pub paths: usize,
    /// The line of each `include!` call.
    pub includes: Vec<usize>,
    /// Each form that makes a file or a module that this reading can not place, in words.
    pub refusals: Vec<String>,
}

/// Whether the tokens of a `cfg` condition hold only in a test build: `test`, or `all(..)` with
/// `test` among its members. The words are compared as the lexer spells them, so a raw identifier
/// `r#test` is no `test`. Any other condition is not read as test-only, and the code stays product
/// code: `any(..)` and `not(..)` can hold in a product build, a feature can be on in one, and
/// `cfg_attr(p, cfg(test))` adds the test condition only where `p` holds, which this reading can
/// not tell. The rule leaves out some conditions that do imply `test`, `not(not(test))` among them.
fn only_in_test_builds(condition: TokenStream) -> bool {
    let trees: Vec<TokenTree> = condition.into_iter().collect();
    match trees.as_slice() {
        [TokenTree::Ident(only)] => only == "test",
        [TokenTree::Ident(head), TokenTree::Group(group)]
            if head == "all" && group.delimiter() == Delimiter::Parenthesis =>
        {
            let mut member: Vec<TokenTree> = Vec::new();
            let mut found = false;
            for tree in group.stream() {
                match tree {
                    TokenTree::Punct(comma) if comma.as_char() == ',' => {
                        found |= is_test_word(&member);
                        member.clear();
                    }
                    other => member.push(other),
                }
            }
            found || is_test_word(&member)
        }
        _ => false,
    }
}

/// Whether `member` is exactly the word `test`.
fn is_test_word(member: &[TokenTree]) -> bool {
    matches!(member, [TokenTree::Ident(only)] if only == "test")
}

/// Whether `attribute` is `cfg(..)` with round brackets and a condition that holds only in a test
/// build.
fn test_only(attribute: &Attribute) -> bool {
    match &attribute.meta {
        Meta::List(list) => {
            list.path.is_ident("cfg")
                && matches!(list.delimiter, MacroDelimiter::Paren(_))
                && only_in_test_builds(list.tokens.clone())
        }
        _ => false,
    }
}

/// Whether the word `word` stands anywhere in `stream`, in a group too.
fn names_word(stream: TokenStream, word: &str) -> bool {
    stream.into_iter().any(|tree| match tree {
        TokenTree::Ident(found) => found == word,
        TokenTree::Group(group) => names_word(group.stream(), word),
        _ => false,
    })
}

/// The literal of the attribute `path = ".."`, when it is exactly that form.
fn path_literal(attribute: &Attribute) -> Option<String> {
    match &attribute.meta {
        Meta::NameValue(pair) => match &pair.value {
            Expr::Lit(expression) => match &expression.lit {
                Lit::Str(text) => Some(text.value()),
                _ => None,
            },
            _ => None,
        },
        _ => None,
    }
}

/// The walk over the tree: the ranges of the code that only a test build compiles, and the module
/// declarations.
#[derive(Default)]
struct Walker {
    /// Whether an inner attribute at the top of the file marks all of it.
    whole: bool,
    /// The first and the end place of each node that a test-only attribute owns.
    ranges: Vec<(Place, Place)>,
    /// Each declaration and the place of its `mod` keyword.
    found: Vec<(ModDecl, Place)>,
    /// The inline modules around the node being walked.
    nested: Vec<String>,
    /// The blocks around the node being walked.
    blocks: usize,
    /// The attributes that name `path`.
    paths: usize,
    /// The ones among them that stand as `path = ".."` on a plain declaration.
    accepted: usize,
    includes: Vec<usize>,
    refusals: Vec<String>,
}

impl Walker {
    /// Marks the whole of `node` when one of its OUTER attributes `attributes` is test-only.
    fn mark<T: Spanned>(&mut self, attributes: &[Attribute], node: &T) {
        if attributes
            .iter()
            .any(|attribute| matches!(attribute.style, AttrStyle::Outer) && test_only(attribute))
        {
            self.mark_all(node);
        }
    }

    /// Marks the whole of `node`.
    fn mark_all<T: Spanned>(&mut self, node: &T) {
        let span = node.span();
        self.ranges
            .push((place_of(span.start()), place_of(span.end())));
    }

    /// Refuses the module and `path` forms in a token stream that this reading does not parse: a
    /// macro's input, the list of an attribute and a node that the syntax crate keeps unparsed.
    fn unparsed(&mut self, stream: TokenStream) {
        let trees: Vec<TokenTree> = stream.into_iter().collect();
        for (at, tree) in trees.iter().enumerate() {
            let next = trees.get(at + 1);
            match tree {
                TokenTree::Group(group) => self.unparsed(group.stream()),
                TokenTree::Ident(word)
                    if word == "mod"
                        && (matches!(next, Some(TokenTree::Ident(_)))
                            || matches!(next, Some(TokenTree::Punct(mark)) if mark.as_char() == '$')) =>
                {
                    self.refusals.push(format!(
                        "line {}: a module declaration inside tokens that are not parsed",
                        word.span().start().line
                    ));
                }
                TokenTree::Punct(mark)
                    if mark.as_char() == '#'
                        && matches!(next, Some(TokenTree::Group(group))
                            if group.delimiter() == Delimiter::Bracket
                                && names_word(group.stream().into_iter().take(1).collect(), "path")) =>
                {
                    self.refusals.push(format!(
                        "line {}: a path attribute inside tokens that are not parsed",
                        mark.span().start().line
                    ));
                }
                _ => {}
            }
        }
    }

    /// The reading, once the walk is done: the marks of each token and the declarations, and the
    /// accounting of the `path` attributes.
    fn finish(mut self, tokens: Vec<Token>) -> Result<Reading, String> {
        if self.paths != self.accepted {
            self.refusals.push(format!(
                "{} path attribute(s) that are not exactly `path = \"..\"` on a plain `mod x;` outside a block and an inline module",
                self.paths - self.accepted.min(self.paths)
            ));
        }
        let places: Vec<Place> = tokens
            .iter()
            .map(|token| (token.line, token.column))
            .collect();
        let mut in_test = vec![self.whole; tokens.len()];
        for (start, end) in &self.ranges {
            let first = places.partition_point(|place| place < start);
            let last = places.partition_point(|place| place < end);
            if places.get(first) != Some(start) {
                return Err(format!(
                    "a node starts at line {} column {}, where no token starts",
                    start.0, start.1
                ));
            }
            in_test[first..last].fill(true);
        }
        let mut modules = Vec::new();
        for (mut declaration, place) in self.found {
            let at = places.binary_search(&place).map_err(|_| {
                format!(
                    "a module declaration at line {} column {} is at no token",
                    place.0, place.1
                )
            })?;
            declaration.in_test = in_test[at];
            modules.push(declaration);
        }
        Ok(Reading {
            tokens,
            in_test,
            modules,
            paths: self.paths,
            includes: self.includes,
            refusals: self.refusals,
        })
    }
}

impl<'ast> Visit<'ast> for Walker {
    fn visit_file(&mut self, file: &'ast syn::File) {
        if file
            .attrs
            .iter()
            .any(|attribute| matches!(attribute.style, AttrStyle::Inner(_)) && test_only(attribute))
        {
            self.whole = true;
        }
        syn::visit::visit_file(self, file);
    }

    // The node kinds are not exhaustive, and a kind that is not listed has no attributes here:
    // its text counts as product code.
    fn visit_item(&mut self, item: &'ast Item) {
        let attributes: &[Attribute] = match item {
            Item::Const(inner) => &inner.attrs,
            Item::Enum(inner) => &inner.attrs,
            Item::ExternCrate(inner) => &inner.attrs,
            Item::Fn(inner) => &inner.attrs,
            Item::ForeignMod(inner) => &inner.attrs,
            Item::Impl(inner) => &inner.attrs,
            Item::Macro(inner) => &inner.attrs,
            Item::Mod(inner) => &inner.attrs,
            Item::Static(inner) => &inner.attrs,
            Item::Struct(inner) => &inner.attrs,
            Item::Trait(inner) => &inner.attrs,
            Item::TraitAlias(inner) => &inner.attrs,
            Item::Type(inner) => &inner.attrs,
            Item::Union(inner) => &inner.attrs,
            Item::Use(inner) => &inner.attrs,
            _ => &[],
        };
        self.mark(attributes, item);
        syn::visit::visit_item(self, item);
    }

    fn visit_impl_item(&mut self, item: &'ast ImplItem) {
        let attributes: &[Attribute] = match item {
            ImplItem::Const(inner) => &inner.attrs,
            ImplItem::Fn(inner) => &inner.attrs,
            ImplItem::Type(inner) => &inner.attrs,
            ImplItem::Macro(inner) => &inner.attrs,
            _ => &[],
        };
        self.mark(attributes, item);
        syn::visit::visit_impl_item(self, item);
    }

    fn visit_trait_item(&mut self, item: &'ast TraitItem) {
        let attributes: &[Attribute] = match item {
            TraitItem::Const(inner) => &inner.attrs,
            TraitItem::Fn(inner) => &inner.attrs,
            TraitItem::Type(inner) => &inner.attrs,
            TraitItem::Macro(inner) => &inner.attrs,
            _ => &[],
        };
        self.mark(attributes, item);
        syn::visit::visit_trait_item(self, item);
    }

    fn visit_item_mod(&mut self, module: &'ast syn::ItemMod) {
        let name = module.ident.unraw().to_string();
        if module.content.is_some() {
            if module.attrs.iter().any(|attribute| {
                matches!(attribute.style, AttrStyle::Inner(_)) && test_only(attribute)
            }) {
                self.mark_all(module);
            }
            self.nested.push(name);
            syn::visit::visit_item_mod(self, module);
            self.nested.pop();
            return;
        }
        let outer: Vec<&Attribute> = module
            .attrs
            .iter()
            .filter(|attribute| {
                matches!(attribute.style, AttrStyle::Outer) && attribute.path().is_ident("path")
            })
            .collect();
        let path = match outer.as_slice() {
            [only] if self.nested.is_empty() && self.blocks == 0 => path_literal(only),
            _ => None,
        };
        if path.is_some() {
            self.accepted += 1;
        }
        let place = place_of(module.mod_token.span.start());
        self.found.push((
            ModDecl {
                name,
                path,
                nested: self.nested.clone(),
                in_block: self.blocks > 0,
                line: place.0,
                in_test: false,
            },
            place,
        ));
        syn::visit::visit_item_mod(self, module);
    }

    fn visit_block(&mut self, block: &'ast syn::Block) {
        self.blocks += 1;
        syn::visit::visit_block(self, block);
        self.blocks -= 1;
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        if call
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "include")
        {
            self.includes.push(call.path.span().start().line);
        }
        syn::visit::visit_macro(self, call);
    }

    fn visit_attribute(&mut self, attribute: &'ast Attribute) {
        if attribute.path().is_ident("path") {
            self.paths += 1;
        } else if attribute.path().is_ident("cfg_attr")
            && let Meta::List(list) = &attribute.meta
            && names_word(list.tokens.clone(), "path")
        {
            self.paths += 1;
        }
        syn::visit::visit_attribute(self, attribute);
    }

    fn visit_token_stream(&mut self, stream: &'ast TokenStream) {
        self.unparsed(stream.clone());
    }
}

/// Reads `text`, the source of one file, as tokens and as a tree, or says why it will not. The
/// checks of [`lex`] are made first, the text is lexed once, and the same stream is flattened to
/// the tokens and parsed to the tree, so each node's spans are the spans of its tokens.
#[allow(dead_code)]
pub fn read_file(text: &str) -> Result<Reading, String> {
    let stream = lex(text).map_err(str::to_owned)?;
    let tokens = flatten(stream.clone()).map_err(str::to_owned)?;
    let file: syn::File = syn::parse2(stream)
        .map_err(|error| format!("{NOT_PARSED}: {error}, line {}", error.span().start().line))?;
    let mut walker = Walker::default();
    walker.visit_file(&file);
    walker.finish(tokens)
}

/// The reading of `text`, the source of the file called `file`; a text that cannot be read fails
/// the case with the file's name and the reason.
#[allow(dead_code)]
pub fn parsed(file: &str, text: &str) -> Reading {
    read_file(text).unwrap_or_else(|reason| panic!("{file} is not read: {reason}"))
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
/// does not read (a link to an absent file among them) is an error, so that no file is skipped.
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
            let kind = std::fs::metadata(&path)
                .map_err(|error| format!("the entry {} does not read: {error}", path.display()))?;
            if kind.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                found.push(path);
            }
        }
    }
    found.sort();
    Ok(found)
}
