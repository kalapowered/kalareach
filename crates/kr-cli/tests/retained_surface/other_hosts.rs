//! What the other host builds: the places of a client crate that a reading's builds cannot compile
//! and a host that the reading did not make can.
//!
//! The compiler's reports of one platform cover the code that platform builds. A place whose `cfg`
//! names another system (`#[cfg(all(test, feature = "testing", target_os = "linux"))]`) is built by
//! that system's platform alone, so no report of this platform covers a token in it, and the closed
//! check would call the token `Unread`. A reading by one platform leaves such a place to the platform
//! that builds it, which reads it with the same check. A reading of both hosts leaves nothing out.
//!
//! The condition is read from the source ([`condition::false_on`]), with `target_os`, `target_family`,
//! `unix` and `windows` known and every other name (`test`, a feature) unknown. A place is left out
//! only where both hold:
//! * its condition is provably false for every system the reading built for: the platform's own and
//!   Windows, which every platform builds; and
//! * its condition is not provably false for a host that the reading did not make.
//!
//! An unknown never leaves a place out. A place whose own condition no host meets
//! (`target_os = "ios"`), one whose condition cannot be read and a file that no module declares stay
//! in the check.
//!
//! The limit: a place is read by its own condition, with no regard to the places around it. A place
//! for one host inside a place for the other host (`#[cfg(target_os = "macos")] mod m {
//! #[cfg(target_os = "linux")] fn f() {} }`) is left by each reading to the other, and no reading
//! reads it. No host builds that code, so no mutation can come from it.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use syn::visit::Visit;

use super::compiler::{Position, extent};
use super::condition;
use super::crate_files;

/// The systems that a platform reads a tree on.
const HOSTS: [&str; 2] = ["linux", "macos"];

/// The system that every platform builds a configuration for as well as its own.
const WINDOWS: &str = "windows";

/// The systems a reading built for, and the hosts it leaves a place to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Systems {
    read: Vec<&'static str>,
    elsewhere: Vec<&'static str>,
}

impl Systems {
    /// The systems of a reading by the platforms named, or none where one of them is no host.
    pub fn of<'a>(platforms: impl IntoIterator<Item = &'a str>) -> Option<Self> {
        let mut named: BTreeSet<&'static str> = BTreeSet::new();
        for platform in platforms {
            named.insert(HOSTS.into_iter().find(|host| *host == platform)?);
        }
        if named.is_empty() {
            return None;
        }
        let elsewhere = HOSTS
            .into_iter()
            .filter(|host| !named.contains(host))
            .collect();
        let mut read: Vec<&'static str> = named.into_iter().collect();
        read.push(WINDOWS);
        Some(Self { read, elsewhere })
    }

    /// Whether a place with these attributes is another host's to read. A condition that cannot be
    /// read leaves nothing out.
    pub fn leaves(&self, attrs: &[syn::Attribute], at: &str) -> bool {
        let false_on = |system: &str| condition::false_on(attrs, at, system).ok();
        self.read
            .iter()
            .all(|system| false_on(system) == Some(true))
            && self
                .elsewhere
                .iter()
                .any(|system| false_on(system) == Some(false))
    }
}

/// The extents of the places of the Rust file `text` that another host builds. A file that does not
/// parse has none: the closed check reads its tokens whole.
pub fn spans(text: &str, file: &str, systems: &Systems) -> Vec<(Position, Position)> {
    let Ok(parsed) = syn::parse_file(text) else {
        return Vec::new();
    };
    if systems.leaves(&parsed.attrs, file) {
        return vec![((1, 1), (usize::MAX, usize::MAX))];
    }
    let mut places = Places {
        systems,
        file,
        spans: Vec::new(),
    };
    places.visit_file(&parsed);
    places.spans
}

/// The files of the crate `krate`, by canonical path, that a walk of its modules from `roots` reaches
/// only through a place another host builds. The two walks differ in that place alone. A walk that
/// fails gives its text, and the closed check then leaves no file of the crate out.
pub fn files(
    krate: &str,
    roots: &[PathBuf],
    root: &Path,
    systems: &Systems,
) -> Result<BTreeSet<PathBuf>, String> {
    let all = crate_files::read_with(krate, roots, root, &|_, _| Ok(true))?;
    let here: BTreeSet<PathBuf> = crate_files::read_with(krate, roots, root, &|attrs, at| {
        Ok(!systems.leaves(attrs, at))
    })?
    .into_iter()
    .collect();
    Ok(all
        .into_iter()
        .filter(|file| !here.contains(file))
        .collect())
}

/// The places of a file that another host builds, found by the attributes on them: an item, an
/// item of an `impl` or a trait, a field and a variant. A statement or an expression with a `cfg`
/// is no place here, and a token in it stays in the check.
struct Places<'a> {
    systems: &'a Systems,
    file: &'a str,
    spans: Vec<(Position, Position)>,
}

impl Places<'_> {
    /// Whether the node is another host's; its extent is kept then, and nothing inside it is read.
    fn left(&mut self, node: &impl quote::ToTokens, attrs: &[syn::Attribute]) -> bool {
        if !self.systems.leaves(attrs, self.file) {
            return false;
        }
        self.spans.extend(extent(&node.to_token_stream()));
        true
    }
}

impl<'ast> Visit<'ast> for Places<'_> {
    fn visit_item(&mut self, node: &'ast syn::Item) {
        if !self.left(node, item_attributes(node)) {
            syn::visit::visit_item(self, node);
        }
    }

    fn visit_impl_item(&mut self, node: &'ast syn::ImplItem) {
        if !self.left(node, impl_item_attributes(node)) {
            syn::visit::visit_impl_item(self, node);
        }
    }

    fn visit_trait_item(&mut self, node: &'ast syn::TraitItem) {
        if !self.left(node, trait_item_attributes(node)) {
            syn::visit::visit_trait_item(self, node);
        }
    }

    fn visit_field(&mut self, node: &'ast syn::Field) {
        if !self.left(node, &node.attrs) {
            syn::visit::visit_field(self, node);
        }
    }

    fn visit_variant(&mut self, node: &'ast syn::Variant) {
        if !self.left(node, &node.attrs) {
            syn::visit::visit_variant(self, node);
        }
    }
}

fn item_attributes(item: &syn::Item) -> &[syn::Attribute] {
    match item {
        syn::Item::Const(node) => &node.attrs,
        syn::Item::Enum(node) => &node.attrs,
        syn::Item::ExternCrate(node) => &node.attrs,
        syn::Item::Fn(node) => &node.attrs,
        syn::Item::ForeignMod(node) => &node.attrs,
        syn::Item::Impl(node) => &node.attrs,
        syn::Item::Macro(node) => &node.attrs,
        syn::Item::Mod(node) => &node.attrs,
        syn::Item::Static(node) => &node.attrs,
        syn::Item::Struct(node) => &node.attrs,
        syn::Item::Trait(node) => &node.attrs,
        syn::Item::TraitAlias(node) => &node.attrs,
        syn::Item::Type(node) => &node.attrs,
        syn::Item::Union(node) => &node.attrs,
        syn::Item::Use(node) => &node.attrs,
        _ => &[],
    }
}

fn impl_item_attributes(item: &syn::ImplItem) -> &[syn::Attribute] {
    match item {
        syn::ImplItem::Const(node) => &node.attrs,
        syn::ImplItem::Fn(node) => &node.attrs,
        syn::ImplItem::Macro(node) => &node.attrs,
        syn::ImplItem::Type(node) => &node.attrs,
        _ => &[],
    }
}

fn trait_item_attributes(item: &syn::TraitItem) -> &[syn::Attribute] {
    match item {
        syn::TraitItem::Const(node) => &node.attrs,
        syn::TraitItem::Fn(node) => &node.attrs,
        syn::TraitItem::Macro(node) => &node.attrs,
        syn::TraitItem::Type(node) => &node.attrs,
        _ => &[],
    }
}
