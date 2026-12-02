//! The limits input of the census: the limit constants of the wire crate, as token text.
//!
//! The source of `crates/kr-protocol/src` is read from git at a commit, so nothing is built and
//! nothing is written. Each `.rs` file there is parsed, in path order, and every `pub const` whose
//! name says it is a limit is recorded by name with the text of the whole item as `proc_macro2`
//! prints it, with the doc attributes taken out, so `pub const MAX_X : usize = 8 * 1024 ;`. The text
//! is the record: values are never evaluated or compared as numbers. A name is a limit when it
//! starts with `MAX_`, ends with `_MAX` or contains `LIMIT`. A name that more than one item defines
//! has the text of each definition, in path order and then source order: the retained record keeps
//! the last of them, and a change to any of them is a change of the name's value. Test code is not
//! read: an item or a module under `#[cfg(test)]` or `#[cfg(all(.., test, ..))]`, the file of an
//! out-of-line module under one, a file whose own attributes say so, and the folders under those. A
//! constant of any other crate is not in this input.
//!
//! Two limits of the file reading, each of which errs towards reading too much, which a comparison
//! with a retained record shows as an extra name and never as a missing one: a file named `lib.rs`,
//! `main.rs` or `mod.rs` is read as a crate root or a `mod.rs`, which is wrong only for a module
//! that is itself called `lib` or `main`; and `cfg(any(test))`, `cfg(not(not(test)))` and the like
//! are read as product code, where only `test` and `all(.., test, ..)` mark code that a test build
//! alone reads.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use proc_macro2::{Delimiter, Group, TokenStream, TokenTree};
use quote::ToTokens as _;
use syn::ext::IdentExt as _;
use syn::punctuated::Punctuated;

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

/// Whether `condition`, the argument of a `cfg`, is false in every build that is no test build:
/// `test`, or an `all` with such a condition among its arguments.
fn is_test_condition(condition: &syn::Meta) -> bool {
    match condition {
        syn::Meta::Path(path) => path.is_ident("test"),
        syn::Meta::List(list) if list.path.is_ident("all") => list
            .parse_args_with(Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated)
            .is_ok_and(|arguments| arguments.iter().any(is_test_condition)),
        _ => false,
    }
}

/// Whether a `cfg` among `attributes` makes what it marks code that only a test build reads.
fn is_test_only(attributes: &[syn::Attribute]) -> bool {
    attributes.iter().any(|attribute| {
        attribute.path().is_ident("cfg")
            && attribute
                .parse_args::<syn::Meta>()
                .is_ok_and(|condition| is_test_condition(&condition))
    })
}

/// The folder that holds the files of the modules that the file at `path` declares.
fn module_folder(path: &Path) -> PathBuf {
    match path.file_name().and_then(|name| name.to_str()) {
        Some("mod.rs" | "lib.rs" | "main.rs") => path.parent().unwrap_or(Path::new("")).to_owned(),
        _ => path.with_extension(""),
    }
}

/// The files of the wire crate that only test code lives in: those of the out-of-line modules that
/// a test-only declaration names, the files whose own attributes say `cfg(test)`, and the folders
/// under them. Their constants are no product constants.
#[derive(Default)]
struct TestFiles {
    files: BTreeSet<PathBuf>,
    folders: Vec<PathBuf>,
}

impl TestFiles {
    /// Adds what the file at `path`, parsed as `file`, declares or is.
    fn add(&mut self, path: &Path, file: &syn::File) {
        let folder = module_folder(path);
        let whole = is_test_only(&file.attrs);
        if whole {
            self.files.insert(path.to_owned());
            self.folders.push(folder.clone());
        }
        self.add_modules(&file.items, &folder, whole);
    }

    /// Adds the out-of-line modules among `items` that are test code, the modules of `folder`.
    fn add_modules(&mut self, items: &[syn::Item], folder: &Path, in_test: bool) {
        for item in items {
            let syn::Item::Mod(module) = item else {
                continue;
            };
            let in_test = in_test || is_test_only(&module.attrs);
            let own = folder.join(module.ident.unraw().to_string());
            match &module.content {
                Some((_, inner)) => self.add_modules(inner, &own, in_test),
                None if in_test => {
                    self.files.insert(own.with_extension("rs"));
                    self.folders.push(own);
                }
                None => {}
            }
        }
    }

    fn covers(&self, path: &Path) -> bool {
        self.files.contains(path) || self.folders.iter().any(|folder| path.starts_with(folder))
    }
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
    let mut parsed = Vec::new();
    for path in files {
        let shown = path.display().to_string();
        let text = git_in(repository, &["show", &format!("{commit}:{shown}")])?;
        let file = syn::parse_file(&text).map_err(|error| format!("{shown}: {error}"))?;
        parsed.push((path, file));
    }
    let mut tests = TestFiles::default();
    for (path, file) in &parsed {
        tests.add(path, file);
    }
    let mut found = BTreeMap::new();
    for (path, file) in &parsed {
        if tests.covers(path) {
            continue;
        }
        collect(&file.items, &mut found);
    }
    Ok(found)
}
