//! The limits input of the census: the limit constants of the wire crate, as token text.
//!
//! The source of `crates/kr-protocol/src` is read from git at a commit, so nothing is built and
//! nothing is written. Each `.rs` file there is parsed, in path order, and every `pub const` whose
//! name says it is a limit is recorded by name with the text of the whole item as `proc_macro2`
//! prints it, with the doc attributes taken out, so `pub const MAX_X : usize = 8 * 1024 ;`. The text
//! is the record: values are never evaluated or compared as numbers. A name is a limit when it
//! starts with `MAX_`, ends with `_MAX` or contains `LIMIT`. A name that more than one item defines
//! has the text of each definition, in path order and then source order: the retained record keeps
//! the last of them, and a change to any of them is a change of the name's value. Code under
//! `#[cfg(test)]` is not read, and a constant of any other crate is not in this input.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use proc_macro2::{Delimiter, Group, TokenStream, TokenTree};
use quote::ToTokens as _;
use syn::ext::IdentExt as _;

use crate::releases::git_in;

/// The wire crate's source, which is the only place this input reads.
pub const SOURCE_DIR: &str = "crates/kr-protocol/src";

/// Whether a constant of this name is a limit.
fn is_limit(name: &str) -> bool {
    name.starts_with("MAX_") || name.ends_with("_MAX") || name.contains("LIMIT")
}

/// `stream` without its doc attributes, at every depth.
fn without_docs(stream: TokenStream) -> TokenStream {
    let mut out: Vec<TokenTree> = Vec::new();
    let mut iterator = stream.into_iter().peekable();
    while let Some(tree) = iterator.next() {
        match tree {
            TokenTree::Punct(punct) if punct.as_char() == '#' => {
                let mut ahead = iterator.clone();
                if matches!(ahead.peek(), Some(TokenTree::Punct(next)) if next.as_char() == '!') {
                    ahead.next();
                }
                if let Some(TokenTree::Group(group)) = ahead.peek()
                    && group.delimiter() == Delimiter::Bracket
                    && matches!(group.stream().into_iter().next(), Some(TokenTree::Ident(ident)) if ident == "doc")
                {
                    ahead.next();
                    iterator = ahead;
                    continue;
                }
                out.push(TokenTree::Punct(punct));
            }
            TokenTree::Group(group) => {
                out.push(TokenTree::Group(Group::new(
                    group.delimiter(),
                    without_docs(group.stream()),
                )));
            }
            other => out.push(other),
        }
    }
    out.into_iter().collect()
}

/// Whether a `cfg` among `attributes` is `#[cfg(test)]`, which no product build reads.
fn is_test_only(attributes: &[syn::Attribute]) -> bool {
    attributes.iter().any(|attribute| {
        attribute.path().is_ident("cfg")
            && attribute
                .parse_args::<syn::Path>()
                .is_ok_and(|path| path.is_ident("test"))
    })
}

fn attributes_of(item: &syn::Item) -> &[syn::Attribute] {
    match item {
        syn::Item::Const(item) => &item.attrs,
        syn::Item::Mod(item) => &item.attrs,
        _ => &[],
    }
}

/// The limit constants of `items`, and of the inline modules in them, added to `found`.
fn collect(items: &[syn::Item], found: &mut BTreeMap<String, Vec<String>>) {
    for item in items {
        if is_test_only(attributes_of(item)) {
            continue;
        }
        match item {
            syn::Item::Mod(module) => {
                if let Some((_, inner)) = &module.content {
                    collect(inner, found);
                }
            }
            syn::Item::Const(constant) => {
                let name = constant.ident.unraw().to_string();
                let text = without_docs(constant.to_token_stream()).to_string();
                if is_limit(&name) && text.starts_with("pub const") {
                    found.entry(name).or_default().push(text);
                }
            }
            _ => {}
        }
    }
}

/// The limit constants of the wire crate at `commit`, by name, each with the token text of every
/// definition of the name, in path order.
///
/// # Errors
///
/// When git cannot be asked, the crate has no source file at `commit`, or a file does not parse.
pub fn limits_at(repository: &Path, commit: &str) -> Result<BTreeMap<String, Vec<String>>, String> {
    let listing = git_in(
        repository,
        &[
            "ls-tree",
            "-r",
            "-z",
            "--name-only",
            commit,
            "--",
            SOURCE_DIR,
        ],
    )?;
    let mut files: Vec<PathBuf> = listing
        .split('\0')
        .filter(|path| path.ends_with(".rs"))
        .map(PathBuf::from)
        .collect();
    if files.is_empty() {
        return Err(format!("{SOURCE_DIR} holds no source file at {commit}"));
    }
    files.sort();
    let mut found = BTreeMap::new();
    for path in files {
        let shown = path.display().to_string();
        let text = git_in(repository, &["show", &format!("{commit}:{shown}")])?;
        let file = syn::parse_file(&text).map_err(|error| format!("{shown}: {error}"))?;
        collect(&file.items, &mut found);
    }
    Ok(found)
}
