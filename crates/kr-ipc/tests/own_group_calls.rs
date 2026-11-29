//! The calls that can change a process's own group or session, and the roster that names them.
//!
//! The signal door compares a number with the group and the session of the process that calls it,
//! and sends a moment later. That holds only while no call changes the process's own group or
//! session between the two. This program holds the list of every place in the product's source that
//! makes such a call (`own_group_calls.txt`) against the source. The members and their targets come
//! from Cargo itself (`cargo metadata --no-deps`, which the test starts, and which reads the
//! manifests and signals and removes nothing): for each workspace member that is not under `tests`,
//! the directory of the root file of each target that is not a test, a benchmark or an example is
//! read whole, and each build script is read as a file. Every file that a module declaration of a
//! read file names is read too, wherever it stands and whatever its ending: a plain `mod x;` is
//! looked up by the compiler's rule (a root and a file that a path attribute names have their
//! modules in their own folder, any other file `x.rs` in the folder `x`), and a plain module that
//! resolves to no file, a path attribute that is not a plain literal, one inside an inline module
//! or a block, an `include!` call, a module declared in tokens that are not parsed, and a file that
//! two routes reach and that declares a plain module fail the case. The companion application's
//! native crates are members too. A case compares what is read with a walk of the checkout that
//! uses no help from Cargo.
//!
//! Items that only a test build compiles (after `#[cfg(test)]` or `#[cfg(all(test, ..))]`) are
//! read like the rest: a test that changes its group or session makes the same call. A file is
//! read as test code only when every declaration that names it stands in such an item, or in a
//! file that is itself read as test code; a file that no declaration names is product code. Each
//! call in test code has a test row of its own in the roster, with its count and the reason `test
//! code`; a product row does not cover it.
//!
//! Each call of the names below is found, and a call that has no row, or a row that has no call,
//! fails the case until the roster says what the call is and when it runs.
//!
//! What this holds, and what it does not. It holds the set of sites, keyed by file, function and
//! name, with a count, and the class of each. A call that can change the caller's own group or
//! session (`setsid`, `setpgid`, `setpgrp`, `login_tty`) with the class `child-only` must stand
//! inside the body of a closure that is written as the argument of a `.pre_exec(` call (`|..|`,
//! `||`, `move |..|` or `move ||`), since only that body runs in the child. A call in another form
//! of argument (a block that evaluates to a closure, a name) counts as outside, and fails the row.
//!
//! The limits, in one list. It reads names in source, so it does not see: a call that a dependency
//! makes, or that a macro of a dependency expands to; a raw system call; a name made from parts, or
//! brought in under another name (`use .. as ..`); a call through a function pointer, in
//! parentheses or with an empty turbofish (`setsid::<>()`); a bare `fork(` or `daemon(`, since the
//! product has functions of those names of its own; a second caller of a wrapper (a row counts the calls inside the wrapper, not the calls of
//! the wrapper); the order of calls, and WHEN each runs, which a person's read decides (a call in
//! the child's closure that a condition skips, or in a closure inside it that nothing calls, still
//! counts as in the child); a closure that is bound to a name before the `.pre_exec(` call and
//! passed by that name (its calls run in the child, but count as outside, so the scan refuses them
//! in the safe direction and the code is written with the closure in the call); a crate outside
//! the workspace. It does not read anything under a member's own `tests`, `benches` or `examples`
//! directory unless a module declaration of a read file names it, nor the members under the
//! repository's `tests` directory, the stand-ins and test programs, which are not linked with the
//! door. It trusts `test` to be off in a product build: a build that is given `--cfg test` (a flag,
//! or a `rustc-cfg` line of a build script) compiles the code after `#[cfg(test)]` as product code,
//! and this scan reads it as test code. A condition other than `test` and `all(test, ..)` is not
//! read as test-only, and the code stays product code, the safe direction: `any(..)` holds in a
//! product build when another member does, `not(..)` holds in one, a feature can be on in one, and
//! `cfg_attr(p, cfg(test))` adds the test condition only where `p` holds, which this scan cannot
//! tell. The narrow rule leaves out some conditions that do imply `test`, `not(not(test))` among
//! them.

#[path = "support/source_scan.rs"]
mod source_scan;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use source_scan::{Kind, ModDecl, Reading, Token, functions, parsed};

/// Names that make a call when a `(` follows and no `.` stands before them.
const CALLS: [&str; 10] = [
    "setsid",
    "setpgid",
    "setpgrp",
    "tcsetpgrp",
    "ioctl_tiocsctty",
    "ioctl_tiocspgrp",
    "forkpty",
    "login_tty",
    "posix_spawn",
    "posix_spawnp",
];

/// Names that make a call only as the end of a path through the C library, the process module or
/// the Unix module: a bare `fork` or `daemon` is often a name of the product's own.
const PATH_CALLS: [&str; 2] = ["fork", "daemon"];

/// Names of a method of a command that runs in the forked child.
const METHODS: [&str; 2] = ["process_group", "pre_exec"];

/// Names of a request code, which count wherever they stand.
const CODES: [&str; 3] = ["TIOCSCTTY", "TIOCSPGRP", "TIOCNOTTY"];

/// The classes a row may have.
const CLASSES: [&str; 3] = ["own-at-start", "child-only", "terminal-only"];

/// Names of a call that can change the caller's own group or session, which a row of the class
/// `child-only` may name only inside a closure that runs in a forked child.
const GROUP_CHANGERS: [&str; 4] = ["setsid", "setpgid", "setpgrp", "login_tty"];

/// One site: the file under the repository's root, the function and the name.
type Site = (String, String, String);

/// What the scan found at one site.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Seen {
    /// How many calls stand in product code.
    count: usize,
    /// How many calls stand in an item that only a test build compiles, or in a file that only a
    /// test build reads.
    in_tests: usize,
    /// The line of the first call of either kind.
    line: usize,
    /// How many of the calls of a name in [`GROUP_CHANGERS`] stand outside the closure of every `.pre_exec(` call.
    outside: usize,
}

/// The sites of `text`, a file called `file`; every call in it counts as test code when `test_file`
/// says that only a test build reads the file.
fn sites_in(file: &str, text: &str, test_file: bool) -> BTreeMap<Site, Seen> {
    let reading = parsed(file, text);
    sites_from(file, &reading.tokens, &reading.in_test, test_file)
}

/// The sites of the tokens of a file called `file`, with `in_tests` saying for each token whether it
/// stands in an item that only a test build compiles. A file that is read as tokens only (it is
/// no Rust file, or no tree is made of it) has no such mark: every token is product code, which
/// counts more calls and never fewer.
fn sites_from(
    file: &str,
    tokens: &[Token],
    in_tests: &[bool],
    test_file: bool,
) -> BTreeMap<Site, Seen> {
    let stands_in = functions(tokens);
    // The token ranges between the parentheses of each `.pre_exec(` call whose argument is a
    // closure written there (`|..|`, `||`, `move |..|` or `move ||`): only the body of that closure
    // runs in the child. An argument that is a block, a name or another expression runs in the
    // parent, or somewhere this scan cannot tell, so a call in it counts as outside.
    let closures: Vec<(usize, usize)> = tokens
        .iter()
        .enumerate()
        .filter(|(at, token)| {
            let head =
                at + 2 + usize::from(tokens.get(at + 2).is_some_and(|next| next.is_word("move")));
            token.is_word("pre_exec")
                && at
                    .checked_sub(1)
                    .is_some_and(|back| tokens[back].is_punct('.'))
                && tokens.get(at + 1).is_some_and(|next| next.is_punct('('))
                && tokens.get(head).is_some_and(|next| next.is_punct('|'))
        })
        .map(|(at, _)| (at + 1, source_scan::closing(tokens, at + 1)))
        .collect();
    let mut found = BTreeMap::new();
    for (at, token) in tokens.iter().enumerate() {
        let Some(word) = token.word() else {
            continue;
        };
        let before = |back: usize| at.checked_sub(back).map(|index| &tokens[index]);
        let call = tokens.get(at + 1).is_some_and(|next| next.is_punct('('));
        let method = before(1).is_some_and(|token| token.is_punct('.'));
        let after_fn = before(1).is_some_and(|token| token.is_word("fn"));
        let along_path = before(1).is_some_and(|token| token.is_punct(':'))
            && before(3)
                .and_then(Token::word)
                .is_some_and(|segment| ["libc", "process", "unistd"].contains(&segment));
        let counts = (CALLS.contains(&word) && call && !method && !after_fn)
            || (PATH_CALLS.contains(&word) && call && along_path)
            || (METHODS.contains(&word) && call && method)
            || CODES.contains(&word);
        if counts {
            let function = stands_in[at].clone().unwrap_or_else(|| "-".to_owned());
            let in_a_child = closures
                .iter()
                .any(|&(open, close)| open < at && at < close);
            let seen = found
                .entry((file.to_owned(), function, word.to_owned()))
                .or_insert(Seen {
                    count: 0,
                    in_tests: 0,
                    line: token.line,
                    outside: 0,
                });
            if test_file || in_tests[at] {
                seen.in_tests += 1;
            } else {
                seen.count += 1;
                if GROUP_CHANGERS.contains(&word) && !in_a_child {
                    seen.outside += 1;
                }
            }
        }
    }
    found
}

/// One target root file of a workspace member, as Cargo's metadata gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Root {
    /// The member's directory.
    package: PathBuf,
    /// The root file of the target.
    file: PathBuf,
    /// The root file as the metadata writes it, before it is made canonical.
    written: PathBuf,
    /// The package's name.
    package_name: String,
    /// The target's name and its kinds.
    name: String,
    kinds: Vec<String>,
    /// The features that the target needs; none when it builds always.
    required_features: Vec<String>,
    /// Whether the target is a build script, which is read as that one file.
    build_script: bool,
}

/// The kinds of target that are compiled into a program or a library of the product.
const PRODUCT_KINDS: [&str; 7] = [
    "lib",
    "rlib",
    "dylib",
    "cdylib",
    "staticlib",
    "bin",
    "custom-build",
];

/// The kinds of target that only a test run or a benchmark run builds.
const TEST_KINDS: [&str; 3] = ["test", "bench", "example"];

/// The roots of the product's targets, from the output of `cargo metadata --no-deps` for the
/// workspace at `root`: every target of every workspace member that is not under `tests`, but the
/// tests, benchmarks and examples. A member without a package record, a target of a kind that is
/// neither a product kind nor a test kind, a root file that sits in its member's own directory (that
/// directory holds the tests), a text that is not the metadata and a workspace with no member are
/// errors. `canonical` makes a path of the metadata comparable with `root`.
fn roots_from(
    json: &str,
    root: &Path,
    canonical: &dyn Fn(&Path) -> Result<PathBuf, String>,
) -> Result<Vec<Root>, String> {
    let metadata: serde_json::Value =
        serde_json::from_str(json).map_err(|error| format!("the metadata is not JSON: {error}"))?;
    let members = metadata["workspace_members"]
        .as_array()
        .ok_or("the metadata has no `workspace_members` list")?;
    if members.is_empty() {
        return Err("the workspace names no member".to_owned());
    }
    let packages = metadata["packages"]
        .as_array()
        .ok_or("the metadata has no `packages` list")?;
    let mut found = Vec::new();
    for member in members {
        let id = member
            .as_str()
            .ok_or("a workspace member id is not a string")?;
        let package = packages
            .iter()
            .find(|package| package["id"].as_str() == Some(id))
            .ok_or_else(|| format!("the member {id} has no package record"))?;
        let manifest = package["manifest_path"]
            .as_str()
            .ok_or_else(|| format!("the member {id} has no manifest path"))?;
        let directory = canonical(
            Path::new(manifest)
                .parent()
                .ok_or_else(|| format!("the manifest path of {id} has no directory"))?,
        )?;
        if directory.starts_with(root.join("tests")) {
            continue;
        }
        let targets = package["targets"]
            .as_array()
            .ok_or_else(|| format!("the member {id} has no `targets` list"))?;
        for target in targets {
            let kinds: Vec<&str> = target["kind"]
                .as_array()
                .ok_or_else(|| format!("a target of {id} has no kind"))?
                .iter()
                .map(|kind| {
                    kind.as_str()
                        .ok_or_else(|| format!("a kind of {id} is not text"))
                })
                .collect::<Result<_, _>>()?;
            if kinds.iter().any(|kind| TEST_KINDS.contains(kind)) {
                continue;
            }
            if kinds.contains(&"proc-macro") {
                return Err(format!(
                    "the member {id} has a procedural-macro target, whose output the scan does not read"
                ));
            }
            if kinds.is_empty() || !kinds.iter().all(|kind| PRODUCT_KINDS.contains(kind)) {
                return Err(format!(
                    "a target of {id} has a kind that the scan does not know: {kinds:?}"
                ));
            }
            let written = PathBuf::from(
                target["src_path"]
                    .as_str()
                    .ok_or_else(|| format!("a target of {id} has no `src_path`"))?,
            );
            let file = canonical(&written)?;
            let build_script = kinds == ["custom-build"];
            if !build_script && file.parent() == Some(directory.as_path()) {
                return Err(format!(
                    "the root file {} sits in the directory of its member, which holds the tests",
                    file.display()
                ));
            }
            let names = |value: &serde_json::Value| -> Vec<String> {
                value
                    .as_array()
                    .map(|list| {
                        list.iter()
                            .filter_map(|item| item.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default()
            };
            found.push(Root {
                package: directory.clone(),
                file,
                written,
                package_name: package["name"]
                    .as_str()
                    .ok_or_else(|| format!("the member {id} has no name"))?
                    .to_owned(),
                name: target["name"]
                    .as_str()
                    .ok_or_else(|| format!("a target of {id} has no name"))?
                    .to_owned(),
                kinds: kinds.iter().map(|kind| (*kind).to_owned()).collect(),
                required_features: names(&target["required-features"]),
                build_script,
            });
        }
    }
    if found.is_empty() {
        return Err("the workspace has no product target".to_owned());
    }
    found.sort_by(|left, right| left.file.cmp(&right.file));
    found.dedup();
    Ok(found)
}

/// What the scan reads of the product: directories read whole (the directory of each root file that
/// is not a build script, without one that stands inside another) and the build scripts, each one
/// file.
#[derive(Debug, PartialEq, Eq)]
struct Reach {
    directories: Vec<PathBuf>,
    scripts: Vec<PathBuf>,
    /// Every root file of the product's targets, build scripts among them, whatever its ending.
    roots: Vec<PathBuf>,
    /// The root files as the metadata writes them (before they are made canonical), each once.
    written: Vec<PathBuf>,
    /// The directory of every member that has a product target.
    members: Vec<PathBuf>,
}

fn reach_from(roots: &[Root]) -> Reach {
    let mut directories: Vec<PathBuf> = Vec::new();
    let mut scripts = Vec::new();
    let mut files: Vec<PathBuf> = roots.iter().map(|root| root.file.clone()).collect();
    files.sort();
    files.dedup();
    for root in roots {
        if root.build_script {
            scripts.push(root.file.clone());
        } else if let Some(directory) = root.file.parent() {
            directories.push(directory.to_path_buf());
        }
    }
    directories.sort();
    directories.dedup();
    let all = directories.clone();
    directories.retain(|directory| {
        !all.iter()
            .any(|other| other != directory && directory.starts_with(other))
    });
    scripts.sort();
    scripts.dedup();
    let mut written: Vec<PathBuf> = roots.iter().map(|root| root.written.clone()).collect();
    written.sort();
    written.dedup();
    let mut members: Vec<PathBuf> = roots.iter().map(|root| root.package.clone()).collect();
    members.sort();
    members.dedup();
    Reach {
        directories,
        scripts,
        roots: files,
        written,
        members,
    }
}

/// The text of `cargo metadata --no-deps` for the workspace at `root`. The command reads the
/// manifests and the lock and prints; `--frozen` forbids the network and a change of the lock. The
/// program that this starts is Cargo itself (the one that runs this test), and it signals and
/// removes nothing.
fn metadata_of(root: &Path) -> Result<String, String> {
    let output = Command::new(env!("CARGO"))
        .args([
            "metadata",
            "--no-deps",
            "--frozen",
            "--format-version",
            "1",
            "--manifest-path",
        ])
        .arg(root.join("Cargo.toml"))
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("cargo metadata does not start: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "cargo metadata failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
                .chars()
                .take(300)
                .collect::<String>()
        ));
    }
    String::from_utf8(output.stdout).map_err(|error| format!("the metadata is not text: {error}"))
}

fn canonicalised(path: &Path) -> Result<PathBuf, String> {
    path.canonicalize()
        .map_err(|error| format!("{} does not resolve: {error}", path.display()))
}

/// The first component of `written` that stands below the checkout `root` and is a symbolic link,
/// or none. Each component is looked at with `symlink_metadata`, which does not follow a link, in
/// the order of the text and BEFORE a later `..` is applied, so a link that a `..` would remove
/// from a reduced path is found: the route `shared/hop/../entry.inc` passes through `shared/hop`
/// when `hop` is a link, whatever `shared/entry.inc` is. A component that does not read counts as
/// no link. `root` is canonical and `written` starts with it; a part of the route outside it is not
/// looked at.
fn linked(root: &Path, written: &Path) -> Option<PathBuf> {
    let mut current = PathBuf::new();
    for component in written.components() {
        match component {
            Component::ParentDir => {
                current.pop();
            }
            Component::CurDir => {}
            other => {
                current.push(other.as_os_str());
                let below = current.starts_with(root) && current != root;
                if below
                    && std::fs::symlink_metadata(&current)
                        .is_ok_and(|found| found.file_type().is_symlink())
                {
                    return Some(current);
                }
            }
        }
    }
    None
}

/// The message for a link that `linked` found on a route.
fn link_on_route(found: &Path) -> String {
    format!("a symbolic link on a source route: {}", found.display())
}

/// Every symbolic link inside `folder`, a member's directory, by path. A link is never followed
/// (`DirEntry::file_type` reports the entry itself), and the folders of built output are not
/// entered, by their names: a link under one of them is no source.
fn links_in(folder: &Path) -> Result<Vec<PathBuf>, String> {
    let mut found = Vec::new();
    let mut pending = vec![folder.to_path_buf()];
    while let Some(next) = pending.pop() {
        let entries = std::fs::read_dir(&next)
            .map_err(|error| format!("the directory {} does not read: {error}", next.display()))?;
        for entry in entries {
            let entry = entry.map_err(|error| {
                format!("an entry of {} does not read: {error}", next.display())
            })?;
            let kind = entry
                .file_type()
                .map_err(|error| format!("{} does not read: {error}", entry.path().display()))?;
            if kind.is_symlink() {
                found.push(entry.path());
            } else if kind.is_dir()
                && !["target", "node_modules", "dist", "dist-harness", ".git"]
                    .contains(&entry.file_name().to_string_lossy().as_ref())
            {
                pending.push(entry.path());
            }
        }
    }
    found.sort();
    Ok(found)
}

/// What the scan reads of the workspace at `root`, a canonical path.
fn reach_of(root: &Path) -> Result<Reach, String> {
    let json = metadata_of(root)?;
    Ok(reach_from(&roots_from(&json, root, &canonicalised)?))
}

/// A route to a file: the file whose declaration names it, and whether that declaration stands in
/// code that only a test build compiles.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Edge {
    from: PathBuf,
    to: PathBuf,
    test_owned: bool,
}

/// The module declarations of `file`, read as `reading`, or the reason that the scan can not place
/// them: a form that makes a module or a path that the reading can not follow, an `include!` call
/// (its file is not followed), and a plain module declared inside a block.
fn modules_of<'a>(file: &Path, reading: &'a Reading) -> Result<&'a [ModDecl], String> {
    if let Some(first) = reading.refusals.first() {
        return Err(format!("{}: {first}", file.display()));
    }
    if let Some(line) = reading.includes.first() {
        return Err(format!(
            "{}:{line}: an include! call, whose file the scan does not follow",
            file.display()
        ));
    }
    if let Some(declaration) = reading
        .modules
        .iter()
        .find(|declaration| declaration.in_block)
    {
        return Err(format!(
            "{}:{}: the module {} is declared inside a block",
            file.display(),
            declaration.line,
            declaration.name
        ));
    }
    Ok(&reading.modules)
}

/// The folder in which the plain modules of `file` are looked for, by the compiler's rule. A target
/// root and a file that a `path` attribute names own the folder that holds them; so do a `mod.rs`
/// file and a file named like a root; any other file has its modules in the folder of its stem.
fn folder_of(file: &Path, owns: bool) -> PathBuf {
    let directory = file.parent().unwrap_or_else(|| Path::new(""));
    let stem = file
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or_default();
    if owns || ["mod", "lib", "main"].contains(&stem) {
        directory.to_path_buf()
    } else {
        directory.join(stem)
    }
}

/// The file that the plain declaration `declaration` of `file` names: `name.rs` or `name/mod.rs`
/// in `folder`, below the folders of the inline modules around the declaration. Two files, and none,
/// are errors that name the file, the module and the paths tried.
fn resolve(file: &Path, folder: &Path, declaration: &ModDecl) -> Result<PathBuf, String> {
    let mut home = folder.to_path_buf();
    home.extend(&declaration.nested);
    let tried = [
        home.join(format!("{}.rs", declaration.name)),
        home.join(&declaration.name).join("mod.rs"),
    ];
    let existing: Vec<&PathBuf> = tried
        .iter()
        .filter(|candidate| candidate.is_file())
        .collect();
    match existing.as_slice() {
        [only] => Ok((*only).clone()),
        _ => Err(format!(
            "{}:{}: the module {} is not one file (tried {} and {})",
            file.display(),
            declaration.line,
            declaration.name,
            tried[0].display(),
            tried[1].display()
        )),
    }
}

/// The files that a product build reads: each root, each file that no declaration names, and each
/// file that a declaration outside test code names in a file that is already in the set. Every other
/// file in `files` is read only by a test build.
fn product_set(roots: &[PathBuf], files: &BTreeSet<PathBuf>, edges: &[Edge]) -> BTreeSet<PathBuf> {
    let named: BTreeSet<&PathBuf> = edges.iter().map(|edge| &edge.to).collect();
    let mut product: BTreeSet<PathBuf> = files
        .iter()
        .filter(|file| !named.contains(file))
        .cloned()
        .collect();
    product.extend(roots.iter().cloned());
    while edges.iter().any(|edge| {
        !edge.test_owned && product.contains(&edge.from) && product.insert(edge.to.clone())
    }) {}
    product
}

/// What the scan read: each file with whether only a test build reads it, and the symbolic links
/// that it found on a route to a file (the files are still read, so a comparison can go on and
/// assert the links apart).
struct Scan {
    files: Vec<(PathBuf, bool)>,
    links: Vec<String>,
}

/// Every file that the scan reads, each with whether only a test build reads it: each `.rs` file
/// under the directories read whole, each root (whatever its ending), and each file that a module
/// declaration of a read file names (whatever its ending, and wherever it stands). A plain module
/// is looked up by the compiler's rule from the way its file was reached, a file reached by two
/// routes that declares a plain module is an error, and so is a module that resolves to no file.
/// Every route, as written, is checked for a symbolic link below the checkout `root` before it is
/// made canonical, in every slice (a module that only another platform builds is read too): a
/// root's `src_path`, a `path` attribute joined to its declaring file's folder, and the file of a
/// plain module.
fn scanned_files(root: &Path, reach: &Reach) -> Result<Scan, String> {
    let mut links: Vec<String> = Vec::new();
    for written in &reach.written {
        links.extend(linked(root, written).map(|found| link_on_route(&found)));
    }
    let mut pending: Vec<PathBuf> = Vec::new();
    for directory in &reach.directories {
        pending.extend(source_scan::rust_files(directory)?);
    }
    pending.extend(reach.roots.iter().cloned());
    let mut readings: BTreeMap<PathBuf, Reading> = BTreeMap::new();
    let mut edges: Vec<Edge> = Vec::new();
    let mut by_path: BTreeSet<PathBuf> = BTreeSet::new();
    let mut folders: BTreeMap<PathBuf, PathBuf> = BTreeMap::new();
    while !pending.is_empty() {
        while let Some(file) = pending.pop() {
            if readings.contains_key(&file) {
                continue;
            }
            let text = std::fs::read_to_string(&file)
                .map_err(|error| format!("{} does not read: {error}", file.display()))?;
            let reading = source_scan::read_file(&text)
                .map_err(|reason| format!("{} is not read: {reason}", file.display()))?;
            let directory = file.parent().ok_or("a source file has no directory")?;
            for declaration in modules_of(&file, &reading)? {
                if let Some(relative) = &declaration.path {
                    links.extend(
                        linked(root, &directory.join(relative)).map(|found| link_on_route(&found)),
                    );
                    let named = canonicalised(&directory.join(relative))?;
                    by_path.insert(named.clone());
                    edges.push(Edge {
                        from: file.clone(),
                        to: named.clone(),
                        test_owned: declaration.in_test,
                    });
                    pending.push(named);
                }
            }
            readings.insert(file, reading);
        }
        let unresolved: Vec<PathBuf> = readings
            .keys()
            .filter(|file| !folders.contains_key(*file))
            .cloned()
            .collect();
        for file in unresolved {
            let folder = folder_of(
                &file,
                reach.roots.contains(&file) || by_path.contains(&file),
            );
            for declaration in readings[&file]
                .modules
                .iter()
                .filter(|declaration| declaration.path.is_none())
            {
                let found = resolve(&file, &folder, declaration)?;
                links.extend(linked(root, &found).map(|found| link_on_route(&found)));
                let named = canonicalised(&found)?;
                edges.push(Edge {
                    from: file.clone(),
                    to: named.clone(),
                    test_owned: declaration.in_test,
                });
                pending.push(named);
            }
            folders.insert(file, folder);
        }
    }
    for (file, folder) in &folders {
        let owns = reach.roots.contains(file) || by_path.contains(file);
        if *folder != folder_of(file, owns) {
            return Err(format!(
                "{}: the folder of its modules depends on the order of reading",
                file.display()
            ));
        }
    }
    for (file, reading) in &readings {
        let Some(plain) = reading
            .modules
            .iter()
            .find(|declaration| declaration.path.is_none())
        else {
            continue;
        };
        let mut routes: Vec<String> = edges
            .iter()
            .filter(|edge| edge.to == *file)
            .map(|edge| edge.from.display().to_string())
            .collect();
        if reach.roots.contains(file) {
            routes.push("a target root".to_owned());
        }
        if routes.len() > 1 {
            return Err(format!(
                "{} is reached by {} and declares the plain module {}",
                file.display(),
                routes.join(" and "),
                plain.name
            ));
        }
    }
    let files: BTreeSet<PathBuf> = readings.keys().cloned().collect();
    let product = product_set(&reach.roots, &files, &edges);
    links.sort();
    links.dedup();
    Ok(Scan {
        files: files
            .into_iter()
            .map(|file| {
                let only = !product.contains(&file);
                (file, only)
            })
            .collect(),
        links,
    })
}

/// Every site in the product's source under `root`, a canonical path.
fn sites_of(root: &Path) -> BTreeMap<Site, Seen> {
    let root = &canonicalised(root).expect("the root resolves");
    let reach = reach_of(root).expect("the members are read");
    let mut found = BTreeMap::new();
    let scan = scanned_files(root, &reach).expect("the files are read");
    assert!(scan.links.is_empty(), "{}", scan.links.join("\n"));
    for (path, test_only) in scan.files {
        let file = path
            .strip_prefix(root)
            .expect("a file under the root")
            .to_string_lossy()
            .into_owned();
        let text = std::fs::read_to_string(&path).expect("a source file reads");
        found.extend(sites_in(&file, &text, test_only));
    }
    found
}

/// One unit of the compiler's record: a target of a member that was built, for a product or for its
/// unit tests, with the files that the compiler listed for it (canonical paths) and the names of
/// its outputs.
#[derive(Debug)]
struct Unit {
    package: PathBuf,
    name: String,
    kinds: Vec<String>,
    root: PathBuf,
    test: bool,
    files: Vec<PathBuf>,
    outputs: Vec<PathBuf>,
}

/// What the scan takes from one record: the units of the members, the folders that the members'
/// build scripts wrote (with the package's name), and the build scripts that set the `test` cfg.
#[derive(Debug, Default)]
struct Record {
    units: Vec<Unit>,
    out_dirs: Vec<(String, PathBuf)>,
    test_cfgs: Vec<String>,
}

/// The words of `text`, split at a space that no backslash escapes (the form of a dependency file).
fn decoded(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut word = String::new();
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        if character == '\\' && characters.peek() == Some(&' ') {
            word.push(' ');
            characters.next();
        } else if character == ' ' {
            if !word.is_empty() {
                found.push(std::mem::take(&mut word));
            }
        } else {
            word.push(character);
        }
    }
    if !word.is_empty() {
        found.push(word);
    }
    found
}

/// The source list of a dependency file: every rule `targets: sources` must hold the same list, the
/// empty rules `source:` must name the same set, `#` lines and blank lines are skipped, and a line
/// of no other shape is an error.
fn dep_sources(text: &str) -> Result<Vec<String>, String> {
    let mut lists: Vec<Vec<String>> = Vec::new();
    let mut empty: BTreeSet<String> = BTreeSet::new();
    for line in text.lines().map(str::trim_end) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(at) = line.find(": ") {
            lists.push(decoded(&line[at + 2..]));
        } else if let Some(name) = line.strip_suffix(':') {
            empty.extend(decoded(name));
        } else {
            return Err(format!(
                "a line of a dependency file has no known shape: {line}"
            ));
        }
    }
    let first = lists
        .first()
        .ok_or("a dependency file has no rule with sources")?;
    if lists.iter().any(|list| list != first) {
        return Err("the rules of a dependency file hold different lists".to_owned());
    }
    if first.iter().cloned().collect::<BTreeSet<String>>() != empty {
        return Err("the empty rules of a dependency file do not name its sources".to_owned());
    }
    Ok(first.clone())
}

/// The units of the members in `json`, a record of `cargo check` or `cargo clippy` with
/// `--message-format=json-render-diagnostics`. A line that does not start with `{` is skipped, one
/// that does and is not JSON is an error, exactly one `build-finished` with success must stand in
/// it, a unit of a member that matches no target of the member is an error, and each unit's one
/// dependency file (`read` gives its text) must list its root file. Every listed path is made
/// canonical (a relative one from `root`) and one that does not resolve is an error.
fn units_of(
    json: &str,
    roots: &[Root],
    root: &Path,
    canonical: &dyn Fn(&Path) -> Result<PathBuf, String>,
    read: &dyn Fn(&Path) -> Option<String>,
) -> Result<Record, String> {
    let text_of = |value: &serde_json::Value, what: &str| -> Result<String, String> {
        value
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| format!("a message of the record has no {what}"))
    };
    let mut record = Record::default();
    let mut finished = 0;
    let mut ids: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut executed: Vec<(String, PathBuf, bool)> = Vec::new();
    for line in json
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with('{'))
    {
        let message: serde_json::Value = serde_json::from_str(line)
            .map_err(|error| format!("a line of the record is not JSON: {error}"))?;
        match message["reason"].as_str() {
            Some("build-finished") => {
                finished += 1;
                if message["success"].as_bool() != Some(true) {
                    return Err("the build in the record did not finish with success".to_owned());
                }
            }
            Some("build-script-executed") => {
                let out = canonical(Path::new(&text_of(&message["out_dir"], "out_dir")?))?;
                let test = message["cfgs"]
                    .as_array()
                    .is_some_and(|cfgs| cfgs.iter().any(|cfg| cfg.as_str() == Some("test")));
                executed.push((text_of(&message["package_id"], "package_id")?, out, test));
            }
            Some("compiler-artifact") => {
                let manifest = text_of(&message["manifest_path"], "manifest_path")?;
                let directory = canonical(
                    Path::new(&manifest)
                        .parent()
                        .ok_or("a manifest path has no directory")?,
                )?;
                ids.insert(
                    text_of(&message["package_id"], "package_id")?,
                    directory.clone(),
                );
                if !roots.iter().any(|member| member.package == directory) {
                    continue;
                }
                let kinds: Vec<String> = message["target"]["kind"]
                    .as_array()
                    .map(|list| {
                        list.iter()
                            .filter_map(|kind| kind.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                if kinds.iter().any(|kind| TEST_KINDS.contains(&kind.as_str())) {
                    continue;
                }
                let name = text_of(&message["target"]["name"], "target name")?;
                if kinds.is_empty()
                    || !kinds
                        .iter()
                        .all(|kind| PRODUCT_KINDS.contains(&kind.as_str()))
                {
                    return Err(format!(
                        "the unit {name} has a kind that the scan does not know: {kinds:?}"
                    ));
                }
                let source = canonical(Path::new(&text_of(
                    &message["target"]["src_path"],
                    "src_path",
                )?))?;
                let target = roots
                    .iter()
                    .find(|member| {
                        member.package == directory
                            && member.name == name
                            && member.kinds == kinds
                            && member.file == source
                    })
                    .ok_or_else(|| {
                        format!(
                            "the unit {name} of {} matches no target of its member",
                            directory.display()
                        )
                    })?;
                let outputs: Vec<PathBuf> = message["filenames"]
                    .as_array()
                    .map(|list| {
                        list.iter()
                            .filter_map(|entry| entry.as_str().map(PathBuf::from))
                            .collect()
                    })
                    .unwrap_or_default();
                let mut candidates = BTreeSet::new();
                for output in &outputs {
                    let (Some(folder), Some(stem)) = (output.parent(), output.file_stem()) else {
                        continue;
                    };
                    let from = if target.build_script {
                        folder.file_name()
                    } else {
                        Some(stem)
                    };
                    let hash = from
                        .map(|text| {
                            text.to_string_lossy()
                                .rsplit('-')
                                .next()
                                .unwrap_or("")
                                .to_owned()
                        })
                        .unwrap_or_default();
                    candidates.insert(folder.join(format!("{}-{hash}.d", name.replace('-', "_"))));
                }
                let found: Vec<(PathBuf, String)> = candidates
                    .into_iter()
                    .filter_map(|path| read(&path).map(|text| (path, text)))
                    .collect();
                let [(path, text)] = found.as_slice() else {
                    return Err(format!(
                        "the unit {name} of {} has {} dependency files, not one",
                        directory.display(),
                        found.len()
                    ));
                };
                let mut files = Vec::new();
                for source_text in
                    dep_sources(text).map_err(|error| format!("{}: {error}", path.display()))?
                {
                    let listed = Path::new(&source_text);
                    let full = if listed.is_absolute() {
                        listed.to_path_buf()
                    } else {
                        root.join(listed)
                    };
                    files.push(canonical(&full).map_err(|error| {
                        format!("the dependency file of the unit {name}: {error}")
                    })?);
                }
                files.sort();
                files.dedup();
                if !files.contains(&target.file) {
                    return Err(format!(
                        "the dependency file of the unit {name} does not list its root file"
                    ));
                }
                record.units.push(Unit {
                    package: directory,
                    name,
                    kinds,
                    root: source,
                    test: message["profile"]["test"]
                        .as_bool()
                        .ok_or("a unit has no profile.test")?,
                    files,
                    outputs,
                });
            }
            _ => {}
        }
    }
    if finished != 1 {
        return Err(format!(
            "the record holds {finished} build-finished messages, not one"
        ));
    }
    if record.units.is_empty() {
        return Err("the record holds no unit of a member".to_owned());
    }
    for (id, out, test) in executed {
        let Some(member) = ids
            .get(&id)
            .and_then(|directory| roots.iter().find(|member| &member.package == directory))
        else {
            continue;
        };
        record.out_dirs.push((member.package_name.clone(), out));
        if test {
            record.test_cfgs.push(id);
        }
    }
    Ok(record)
}

/// The hex SHA-256 of `bytes`.
fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// A file that a product build reads and that is not read as code: its key (a path from the
/// checkout with `/`, or `out:<package>/<path from the build script's folder>`), the SHA-256 of its
/// bytes (none only for a file that no product unit lists, and for a generated file, whose bytes
/// follow the build's environment) and why.
struct Pin {
    key: String,
    sha256: Option<String>,
    #[allow(dead_code)]
    reason: String,
}

/// The pinned files of the product.
const DATA_FILES: [(&str, Option<&str>, &str); 18] = [
    (
        "bundled-plugins/targets/packages/kalareach/claude-code/0.5.0/README.md",
        Some("3134eb0cfde9e7c2c6a3f0c3301fc307c34e415c96bca6976407559f7e089fde"),
        "a bundled plugin's readme, included as bytes at crates/kr-plugin-catalogue/src/bundled_files.rs:57",
    ),
    (
        "bundled-plugins/targets/packages/kalareach/codex/0.2.1/README.md",
        Some("e276b90ffb7c32c01b8c8bad288852435643ffd60dc57b3067e1d56322cce971"),
        "a bundled plugin's readme, included as bytes at crates/kr-plugin-catalogue/src/bundled_files.rs:120",
    ),
    (
        "bundled-plugins/targets/packages/kalareach/example-declarative/0.1.0/README.md",
        Some("8696fa4d9de1f26d0b021aff9a30545d086a30fff8f6298ba7d84f13dbbfec8e"),
        "a bundled plugin's readme, included as bytes at crates/kr-plugin-catalogue/src/bundled_files.rs:162",
    ),
    (
        "bundled-plugins/targets/packages/kalareach/gemini-cli/0.5.0/README.md",
        Some("48ffece46c598c4532e00ed13cda2223932eeaa76dda8738842770748807f8b3"),
        "a bundled plugin's readme, included as bytes at crates/kr-plugin-catalogue/src/bundled_files.rs:190",
    ),
    (
        "bundled-plugins/targets/packages/kalareach/kimi-cli/0.1.1/README.md",
        Some("5c1b2634dc9b0ba424264c22c52c3d1d7afc2616239db04db3403809d8946824"),
        "a bundled plugin's readme, included as bytes at crates/kr-plugin-catalogue/src/bundled_files.rs:253",
    ),
    (
        "bundled-plugins/targets/packages/kalareach/kimi-code-cli/0.2.1/README.md",
        Some("53f57fd74212cc387a3091577ae75d3bc8181b6e48b735b4bc2888fd22fdccb6"),
        "a bundled plugin's readme, included as bytes at crates/kr-plugin-catalogue/src/bundled_files.rs:295",
    ),
    (
        "bundled-plugins/targets/packages/kalareach/opencode-attach/0.1.1/README.md",
        Some("9fd3c38181f8889baf776474ddc6eb881f419a38124a1f42613ec275010bd825"),
        "a bundled plugin's readme, included as bytes at crates/kr-plugin-catalogue/src/bundled_files.rs:337",
    ),
    (
        "bundled-plugins/targets/packages/kalareach/opencode/0.2.1/README.md",
        Some("8bb98bdafb200588b3ce3761b25c490f28cec70ea4a622a6e6a7ca5b314682bb"),
        "a bundled plugin's readme, included as bytes at crates/kr-plugin-catalogue/src/bundled_files.rs:379",
    ),
    (
        "bundled-plugins/targets/packages/kalareach/qoder-cli/0.5.0/README.md",
        Some("bbe7aea4ee59d8c6712bbc6526384de9d48ff76857e437be4c96ed3403168c9b"),
        "a bundled plugin's readme, included as bytes at crates/kr-plugin-catalogue/src/bundled_files.rs:421",
    ),
    (
        "crates/kr-describe/profiles/minicpm5-2b-q4-k-m.json.sig",
        Some("2f9b106bf2faadc79b1e8e1a11ed181fb9bf0ac72b7f6babbd750b97da95d82d"),
        "a profile's signature, included as text at crates/kr-describe/src/profile.rs:794",
    ),
    (
        "crates/kr-boundary-windows/clippy.toml",
        Some("81aa7e7b9a05962a1035a819851e1e9410597d556b05e0111775c65905947f55"),
        "the clippy configuration of this package, which the linter reads and every clippy unit of the package lists; TOML, not code",
    ),
    (
        "crates/kr-worker/clippy.toml",
        Some("56150da3e1cd6fcee23bd4f4075e901b3f2fde0e064fd6714cd5d0907ffa4c51"),
        "the clippy configuration of this package, which the linter reads and every clippy unit of the package lists; TOML, not code",
    ),
    (
        "fixtures/plugins/catalogue/development/targets/packages/kalareach/example-declarative/0.1.0/README.md",
        Some("8696fa4d9de1f26d0b021aff9a30545d086a30fff8f6298ba7d84f13dbbfec8e"),
        "the example plugin's readme, included as bytes at crates/kr-worker/src/broker/connectors.rs:1109",
    ),
    (
        "skills/kalareach-contact/SKILL.md",
        Some("3c6b2cc0915d85d8e6811fa31ae1cdd45e21b54dc55f3c23fa8be6d975a2fbdd"),
        "the contact skill's text, included at crates/kr-controller/src/agent_tools.rs:46; it starts with a front matter",
    ),
    (
        "skills/kalareach-contact/TOOLS.md",
        Some("ceb683dfca34a8a54e243d62788ad0cbf8c3ab159de7f9fc42ba7fb8fd71132f"),
        "the contact skill's tool list, included at crates/kr-controller/src/agent_tools.rs:49",
    ),
    (
        "crates/kr-cli/tests/startup.rs",
        None,
        "read as text by a unit test at crates/kr-cli/src/host_stop/tests/guide.rs:19; only a test build lists it, so it has no hash",
    ),
    (
        "out:companion-tauri/aa2e526f1f88fa0a23217584974aaaabd32d47342c168c8cf921633943ea0b60",
        None,
        "the default window icon's RGBA pixels, which tauri::generate_context!() (apps/companion/src-tauri/src/lib.rs:208) decodes from icons/32x32.png and writes to the build script's output folder, named by the blake3 checksum of those bytes; generated, not code; a different icon is another name",
    ),
    (
        "out:companion-tauri/push_gateway_origin",
        None,
        "the record that apps/companion/src-tauri/build_push_gateway.rs:52 writes and apps/companion/src-tauri/src/push_origin.rs:37 includes; generated, not code, and its content follows KR_PUSH_GATEWAY_ORIGIN and KR_OFFICIAL_BUILD",
    ),
];

fn data_files() -> Vec<Pin> {
    DATA_FILES
        .iter()
        .map(|(key, sha256, reason)| Pin {
            key: (*key).to_owned(),
            sha256: sha256.map(str::to_owned),
            reason: (*reason).to_owned(),
        })
        .collect()
}

/// What the comparison of a record with the scan found.
#[derive(Debug, Default)]
struct Compared {
    problems: Vec<String>,
    sites: BTreeMap<Site, Seen>,
    files: usize,
    read_tokens: usize,
    pinned: usize,
    generated: usize,
    linter_inputs: usize,
    unread_in_tests: usize,
    /// The keys of the pins that a listed file matched, and the bytes of each such file that a
    /// product unit lists.
    used: BTreeSet<String>,
    pinned_bytes: Vec<(String, Vec<u8>)>,
}

/// The offset in `text` of the word that follows each `::`, after the white space, the line
/// comments, the block comments (which nest) and the raw-name prefix `r#` that the compiler skips
/// there.
fn starts_after_path(text: &str) -> BTreeSet<usize> {
    let mut starts = BTreeSet::new();
    for (at, _) in text.match_indices("::") {
        let mut rest = &text[at + 2..];
        loop {
            rest = rest.trim_start();
            if let Some(comment) = rest.strip_prefix("//") {
                rest = comment.split_once('\n').map_or("", |(_, tail)| tail);
            } else if let Some(comment) = rest.strip_prefix("/*") {
                let (mut depth, mut skipped) = (1_usize, 0_usize);
                let marks = comment.as_bytes();
                while skipped + 1 < marks.len() && depth > 0 {
                    match &marks[skipped..skipped + 2] {
                        b"/*" => {
                            depth += 1;
                            skipped += 2;
                        }
                        b"*/" => {
                            depth -= 1;
                            skipped += 2;
                        }
                        _ => skipped += 1,
                    }
                }
                rest = if depth == 0 { &comment[skipped..] } else { "" };
            } else {
                break;
            }
        }
        let rest = rest.strip_prefix("r#").unwrap_or(rest);
        starts.insert(text.len() - rest.len());
    }
    starts
}

/// The words of `bytes` that no pin may hold: a name of a call, a method or a code of the scan, or
/// `fork` or `daemon` after `::`.
fn pinned_words(bytes: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(bytes);
    let after_path = starts_after_path(&text);
    let mut spans = Vec::new();
    let mut begin: Option<usize> = None;
    for (at, character) in text.char_indices() {
        let in_word = character.is_alphanumeric() || character == '_';
        match (in_word, begin) {
            (true, None) => begin = Some(at),
            (false, Some(from)) => {
                spans.push((from, at));
                begin = None;
            }
            _ => {}
        }
    }
    if let Some(from) = begin {
        spans.push((from, text.len()));
    }
    spans
        .into_iter()
        .filter_map(|(from, to)| {
            let word = &text[from..to];
            let listed = CALLS.contains(&word) || METHODS.contains(&word) || CODES.contains(&word);
            let on_path = PATH_CALLS.contains(&word) && after_path.contains(&from);
            (listed || on_path).then(|| word.to_owned())
        })
        .collect()
}

/// The clippy file that applies to the package in `folder`: the nearest `.clippy.toml` or
/// `clippy.toml` from that folder up to the checkout `root`, in the order of clippy's own search.
fn clippy_file(root: &Path, folder: &Path) -> Option<PathBuf> {
    folder
        .ancestors()
        .take_while(|directory| directory.starts_with(root))
        .find_map(|directory| {
            [".clippy.toml", "clippy.toml"]
                .iter()
                .map(|name| directory.join(name))
                .find(|file| file.is_file())
        })
}

/// Compares the files that a record lists for the units of its members with what the scan read,
/// in the order of the rule (a file is product code until it has been read): the checkout's
/// manifest is skipped in a unit that also lists the clippy file of its package (the linter reads
/// both); a file under a build script's output folder must be pinned by its key (a hash only
/// where the file is not generated) and is read as code too; a file the scan knows must be product
/// where a product build lists it; a `.rs` of the checkout that the scan does not know is a
/// problem; every other file is read as code (a call in it is a site that fails by name) and,
/// when no reader reads it, accepted only by its pin. A listed file must be no newer than
/// `modified`, the time of the record.
fn compiled_problems(
    root: &Path,
    record: &Record,
    scan: &BTreeMap<PathBuf, bool>,
    pins: &[Pin],
    modified: std::time::SystemTime,
) -> Compared {
    let mut out = Compared::default();
    let shown = |path: &Path| {
        path.strip_prefix(root)
            .map(|rest| rest.to_string_lossy().into_owned())
            .unwrap_or_else(|_| path.display().to_string())
    };
    let manifest = root.join("Cargo.toml");
    let mut listed: BTreeMap<PathBuf, (bool, bool)> = BTreeMap::new();
    for unit in &record.units {
        let linter = clippy_file(root, &unit.package);
        for path in &unit.files {
            if *path == manifest
                && linter
                    .as_ref()
                    .is_some_and(|file| unit.files.contains(file))
            {
                out.linter_inputs += 1;
                continue;
            }
            let slot = listed.entry(path.clone()).or_default();
            if unit.test {
                slot.1 = true;
            } else {
                slot.0 = true;
            }
        }
    }
    for (path, &(product, _)) in &listed {
        out.files += 1;
        let name = shown(path);
        if std::fs::metadata(path)
            .and_then(|found| found.modified())
            .is_ok_and(|time| time > modified)
        {
            out.problems
                .push(format!("{name} changed after the record was made"));
        }
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) => {
                out.problems.push(format!("{name} does not read: {error}"));
                continue;
            }
        };
        let hash = sha256_hex(&bytes);
        let generated = record
            .out_dirs
            .iter()
            .find(|(_, dir)| path.starts_with(dir));
        let key = match generated {
            Some((package, dir)) => format!(
                "out:{package}/{}",
                path.strip_prefix(dir).unwrap_or(path).to_string_lossy()
            ),
            None => name.clone(),
        };
        let pin = pins.iter().find(|pin| pin.key == key);
        if let Some(pin) = pin {
            out.used.insert(pin.key.clone());
            if product {
                out.pinned_bytes.push((pin.key.clone(), bytes.clone()));
            }
        }
        let judge = |out: &mut Compared| {
            if let Some(pin) = pin {
                match &pin.sha256 {
                    Some(pinned) if *pinned != hash => out.problems.push(format!(
                        "a data file changed since it was judged: {key} (pinned {pinned}, now {hash})"
                    )),
                    None if product && generated.is_none() => out.problems.push(format!(
                        "the pin of {key} has no hash, and a product build lists the file"
                    )),
                    _ => {}
                }
            }
        };
        let reading = std::str::from_utf8(&bytes)
            .map_err(|_| "bytes that are not UTF-8")
            .and_then(source_scan::read_tokens);
        let read_as_code = |out: &mut Compared| {
            if let Ok(tokens) = &reading {
                out.read_tokens += 1;
                let marks = vec![false; tokens.len()];
                for (site, seen) in sites_from(&name, tokens, &marks, !product) {
                    out.sites.insert(site, seen);
                }
            }
        };
        if generated.is_some() {
            out.generated += 1;
            if pin.is_none() {
                out.problems
                    .push(format!("a member compiles a generated file: {key}"));
            }
            judge(&mut out);
            read_as_code(&mut out);
            continue;
        }
        if let Some(&only) = scan.get(path) {
            if product && only {
                out.problems.push(format!(
                    "{name} is compiled in a product build and read by the scan as test-only"
                ));
            }
            continue;
        }
        if path.starts_with(root) && path.extension().is_some_and(|ending| ending == "rs") {
            if product {
                out.problems.push(format!(
                    "{name} is compiled in a product build and not read by the scan"
                ));
            } else if pin.is_none() {
                out.problems.push(format!(
                    "{name} is compiled in a test build and not read by the scan"
                ));
            }
            judge(&mut out);
            continue;
        }
        judge(&mut out);
        match &reading {
            Ok(_) => read_as_code(&mut out),
            Err(reason) if product => {
                out.pinned += usize::from(pin.is_some());
                if pin.is_none() {
                    out.problems.push(format!(
                        "{name} is compiled in a product build and cannot be read as code: {reason}"
                    ));
                }
            }
            Err(_) => out.unread_in_tests += 1,
        }
    }
    let rows: Vec<String> = out
        .sites
        .iter()
        .map(|((file, function, word), seen)| {
            let by = if seen.count > 0 {
                "a product build"
            } else {
                "a test build"
            };
            format!("{file}: {by} reads it as code, and the call {word} in {function} has no row")
        })
        .collect();
    out.problems.extend(rows);
    out
}

/// The files that a product unit of the family package `package` lists must be `.rs` files under
/// its `src` folder, or the linter's inputs; a data file or a file of another folder is compiled
/// into the package and is not read by the family scan.
fn family_problems(root: &Path, package: &Path, record: &Record) -> Vec<String> {
    let (manifest, clippy) = (root.join("Cargo.toml"), root.join("clippy.toml"));
    let mut found = Vec::new();
    for unit in record
        .units
        .iter()
        .filter(|unit| !unit.test && unit.package == package && unit.kinds != ["custom-build"])
    {
        for path in &unit.files {
            let source = path.starts_with(package.join("src"))
                && path.extension().is_some_and(|ending| ending == "rs");
            let input = *path == clippy || (*path == manifest && unit.files.contains(&clippy));
            if !source && !input {
                found.push(format!(
                    "{} is compiled into {} and not read by the family scan",
                    path.strip_prefix(root).unwrap_or(path).display(),
                    package.strip_prefix(root).unwrap_or(package).display()
                ));
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

/// The problems of the pinned list over every record that was compared: a pin that no record
/// lists, a key twice, and a pinned file whose bytes hold a word that the scan looks for.
fn pin_problems(pins: &[Pin], compared: &[&Compared]) -> Vec<String> {
    let mut found = Vec::new();
    for pin in pins {
        if !compared.iter().any(|each| each.used.contains(&pin.key)) {
            found.push(format!("a pin that no record lists: {}", pin.key));
        }
    }
    let keys: BTreeSet<&String> = pins.iter().map(|pin| &pin.key).collect();
    if keys.len() != pins.len() {
        found.push("a key stands twice in the pinned list".to_owned());
    }
    for (key, bytes) in compared.iter().flat_map(|each| &each.pinned_bytes) {
        for word in pinned_words(bytes) {
            found.push(format!("the pinned bytes of {key} hold the word {word}"));
        }
    }
    found.sort();
    found.dedup();
    found
}

/// The product targets that no unit of the record builds: each needs an entry of `unbuilt` (the
/// package's name, the target's name and its kind), and only a target that needs features may have
/// one; an entry whose target has a unit, or whose target does not exist, is a problem.
fn unbuilt_problems(
    roots: &[Root],
    record: &Record,
    unbuilt: &[(&str, &str, &str)],
) -> Vec<String> {
    let mut found = Vec::new();
    let mut touched = BTreeSet::new();
    for target in roots {
        let built = record.units.iter().any(|unit| {
            !unit.test
                && unit.package == target.package
                && unit.name == target.name
                && unit.kinds == target.kinds
                && unit.root == target.file
        });
        let entry = unbuilt.iter().position(|(package, name, kind)| {
            *package == target.package_name && *name == target.name && target.kinds == [*kind]
        });
        let what = format!("the target {} of {}", target.name, target.package_name);
        if let Some(at) = entry {
            touched.insert(at);
        }
        match (built, entry) {
            (true, None) => {}
            (true, Some(_)) => found.push(format!(
                "{what} has a unit and an entry of the unbuilt list"
            )),
            (false, None) => found.push(format!(
                "{what} has no unit in the record and no entry of the unbuilt list"
            )),
            (false, Some(_)) if target.required_features.is_empty() => {
                found.push(format!("{what} needs no feature, so it may not be unbuilt"));
            }
            (false, Some(_)) => {}
        }
    }
    for (at, (package, name, _)) in unbuilt.iter().enumerate() {
        if !touched.contains(&at) {
            found.push(format!(
                "the entry of the unbuilt list for {name} of {package} names no target"
            ));
        }
    }
    found
}

/// The triple of the Windows slice, as a folder of its outputs.
const WINDOWS_TRIPLE: &str = "x86_64-pc-windows-gnu";

/// The targets that the host record does not build, by package name, target name and kind. Each
/// needs features that no unit of the record turns on.
const UNBUILT: [(&str, &str, &str); 1] = [
    // A stand-in program that needs the `testing` feature, which no unit of the host record turns on.
    ("kr-boundary-windows", "kr-launch-stand-in", "bin"),
];

/// What a slice's record must be: the units of the Windows slice have the triple's folder among
/// their outputs and those of the host slice have none (a build script is a host unit in both),
/// the family package has a product unit, and no build script sets the `test` cfg.
fn slice_problems(slice: &str, record: &Record, family: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let on_triple = |unit: &Unit| {
        unit.outputs.iter().any(|output| {
            output
                .components()
                .any(|part| part.as_os_str() == WINDOWS_TRIPLE)
        })
    };
    for unit in record
        .units
        .iter()
        .filter(|unit| unit.kinds != ["custom-build"])
    {
        match (slice, on_triple(unit)) {
            ("windows", false) => found.push(format!(
                "the unit {} of the windows record has no {WINDOWS_TRIPLE} folder",
                unit.name
            )),
            ("host", true) => found.push(format!(
                "the unit {} of the host record has a {WINDOWS_TRIPLE} folder",
                unit.name
            )),
            _ => {}
        }
    }
    if !record
        .units
        .iter()
        .any(|unit| !unit.test && unit.package == family)
    {
        found.push(format!(
            "the {slice} record holds no product unit of the family package"
        ));
    }
    found.extend(
        record
            .test_cfgs
            .iter()
            .map(|id| format!("the build script of {id} sets the test cfg")),
    );
    found
}

/// The rows of the roster: what each name is, and what each site is.
#[derive(Debug, Default)]
struct Roster {
    /// Name to the classes a site of it may have.
    kinds: BTreeMap<String, Vec<String>>,
    /// Site to its count and class.
    sites: BTreeMap<Site, (usize, String)>,
    /// Site to the count of its calls that stand in test code.
    tests: BTreeMap<Site, usize>,
}

/// Reads the roster `text`, or says what is wrong with a line.
fn read_roster(text: &str) -> Result<Roster, String> {
    let mut roster = Roster::default();
    for (number, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split(" | ").map(str::trim).collect();
        let place = format!("roster line {}", number + 1);
        match fields.as_slice() {
            ["kind", name, classes, note] if !note.is_empty() => {
                let classes: Vec<String> = classes.split(',').map(str::to_owned).collect();
                if let Some(bad) = classes
                    .iter()
                    .find(|class| !CLASSES.contains(&class.as_str()))
                {
                    return Err(format!("{place}: `{bad}` is no class"));
                }
                if roster.kinds.insert((*name).to_owned(), classes).is_some() {
                    return Err(format!("{place}: {name} twice"));
                }
            }
            ["site", file, function, name, count, class, note] if !note.is_empty() => {
                let count: usize = count
                    .parse()
                    .map_err(|_| format!("{place}: `{count}` is no count"))?;
                let key = (
                    (*file).to_owned(),
                    (*function).to_owned(),
                    (*name).to_owned(),
                );
                if roster
                    .sites
                    .insert(key, (count, (*class).to_owned()))
                    .is_some()
                {
                    return Err(format!("{place}: {file} {function} {name} twice"));
                }
            }
            ["test", file, function, name, count, "test code"] => {
                let count: usize = count
                    .parse()
                    .map_err(|_| format!("{place}: `{count}` is no count"))?;
                let key = (
                    (*file).to_owned(),
                    (*function).to_owned(),
                    (*name).to_owned(),
                );
                if roster.tests.insert(key, count).is_some() {
                    return Err(format!("{place}: {file} {function} {name} twice"));
                }
            }
            _ => {
                return Err(format!(
                    "{place}: not a kind row, a site row with a note or a test row with the reason `test code`"
                ));
            }
        }
    }
    Ok(roster)
}

/// What is wrong between `found` and `roster`, as sentences; none when they agree.
fn problems(found: &BTreeMap<Site, Seen>, roster: &Roster) -> Vec<String> {
    let mut wrong = Vec::new();
    let names: Vec<&str> = CALLS
        .iter()
        .chain(&PATH_CALLS)
        .chain(&METHODS)
        .chain(&CODES)
        .copied()
        .collect();
    for name in &names {
        if !roster.kinds.contains_key(*name) {
            wrong.push(format!("the roster has no kind row for {name}"));
        }
    }
    for name in roster.kinds.keys() {
        if !names.contains(&name.as_str()) {
            wrong.push(format!(
                "the roster has a kind row for {name}, which is not searched"
            ));
        }
    }
    for (site, seen) in found {
        let Seen {
            count,
            in_tests,
            line,
            outside,
        } = *seen;
        if in_tests > 0 {
            match roster.tests.get(site) {
                None => wrong.push(format!(
                    "{} line {line} calls {} in {} in test code: no test row",
                    site.0, site.2, site.1
                )),
                Some(rostered) if *rostered != in_tests => wrong.push(format!(
                    "{} calls {} {in_tests} times in {} in test code, and the test row says {rostered}",
                    site.0, site.2, site.1
                )),
                Some(_) => {}
            }
        }
        match roster.sites.get(site).filter(|_| count > 0) {
            None if count == 0 => {}
            None => wrong.push(format!(
                "{} line {line} calls {} in {}: no row",
                site.0, site.2, site.1
            )),
            Some((rostered, class)) => {
                if *rostered != count {
                    wrong.push(format!(
                        "{} calls {} {count} times in {}, and the row says {rostered}",
                        site.0, site.2, site.1
                    ));
                }
                if !roster
                    .kinds
                    .get(&site.2)
                    .is_some_and(|classes| classes.contains(class))
                {
                    wrong.push(format!(
                        "{} {} {}: class {class} is not one of the kind's",
                        site.0, site.1, site.2
                    ));
                }
                if class == "child-only" && outside > 0 {
                    wrong.push(format!(
                        "{} calls {} {outside} times in {} outside the closure of a `.pre_exec(` call, and the row says child-only",
                        site.0, site.2, site.1
                    ));
                }
            }
        }
    }
    for site in roster
        .sites
        .keys()
        .filter(|site| found.get(*site).is_none_or(|seen| seen.count == 0))
    {
        wrong.push(format!(
            "row {} {} {}: no such call",
            site.0, site.1, site.2
        ));
    }
    for site in roster
        .tests
        .keys()
        .filter(|site| found.get(*site).is_none_or(|seen| seen.in_tests == 0))
    {
        wrong.push(format!(
            "test row {} {} {}: no such call in test code",
            site.0, site.1, site.2
        ));
    }
    wrong
}

fn roster_text() -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/own_group_calls.txt"))
        .expect("the roster reads")
}

#[test]
fn every_call_that_can_change_a_processs_own_group_or_session_has_its_row() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let roster = read_roster(&roster_text()).expect("the roster is well formed");
    let wrong = problems(&sites_of(&root), &roster);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The two calls that change the caller's own session stand where the roster says, and each is the
/// class `own-at-start`: no other row is, so a call that may run after the door is first used has
/// to be a row that a person ruled on.
#[test]
fn only_the_two_starts_of_a_process_change_its_own_session() {
    let roster = read_roster(&roster_text()).expect("the roster is well formed");
    let own: Vec<(&str, &str)> = roster
        .sites
        .iter()
        .filter(|(_, (_, class))| class == "own-at-start")
        .map(|((file, function, _), _)| (file.as_str(), function.as_str()))
        .collect();
    assert_eq!(
        own,
        [
            ("crates/kr-controller/src/bin/kr-controller.rs", "main"),
            (
                "crates/kr-worker/src/bin/kr-worker.rs",
                "detach_from_the_launcher"
            ),
        ]
    );
}

/// The product's source as a plain walk of the checkout finds it, with no help from Cargo: below
/// `crates` and `apps`, each `build.rs` and each `.rs` file that has a directory named `src` above
/// it, leaving out the directories of built output and, outside `src`, the directories of
/// packages' tests, benchmarks, examples and fixtures.
fn walked_sources(root: &Path) -> Vec<PathBuf> {
    fn walk(directory: &Path, in_src: bool, found: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(directory).expect("a directory reads") {
            let path = entry.expect("an entry reads").path();
            let name = path
                .file_name()
                .expect("a name")
                .to_string_lossy()
                .into_owned();
            if path.is_dir() {
                let built = ["target", "node_modules", "dist", "dist-harness", ".git"];
                let tests = ["tests", "benches", "examples", "fixtures"];
                if !built.contains(&name.as_str()) && (in_src || !tests.contains(&name.as_str())) {
                    walk(&path, in_src || name == "src", found);
                }
            } else if name.ends_with(".rs") && (in_src || name == "build.rs") {
                found.push(path);
            }
        }
    }
    let mut found = Vec::new();
    for top in ["crates", "apps"] {
        walk(&root.join(top), false, &mut found);
    }
    found.sort();
    found
}

/// The scan reads the directories of the product's targets (the companion application's native
/// crates among them) from Cargo's own list of the workspace's members, each root file, and each
/// file that a module declaration of a read file names, and what a plain walk of the checkout finds
/// as product source is all read.
#[test]
fn the_scan_reads_every_workspace_member_outside_tests() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("the root resolves");
    let reach = reach_of(&root).expect("the members are read");
    let relative = |path: &PathBuf| {
        path.strip_prefix(&root)
            .expect("a path under the root")
            .to_string_lossy()
            .into_owned()
    };
    let names: Vec<String> = reach.directories.iter().map(relative).collect();
    for member in [
        "apps/companion/src-tauri/src",
        "apps/companion/native/platform/src",
        "apps/companion/native/preview/src",
        "crates/kr-ipc/src",
        "crates/kr-worker/src",
    ] {
        assert!(
            names.iter().any(|name| name == member),
            "{member} is read: {names:?}"
        );
    }
    assert!(
        names.iter().all(|name| !name.starts_with("tests/")),
        "no member under tests is read: {names:?}"
    );
    let scripts: Vec<String> = reach.scripts.iter().map(relative).collect();
    for script in [
        "crates/kr-crypto/build.rs",
        "crates/kr-describe-model/build.rs",
        "apps/companion/src-tauri/build.rs",
    ] {
        assert!(
            scripts.iter().any(|name| name == script),
            "{script} is read: {scripts:?}"
        );
    }
    let scan = scanned_files(&root, &reach).expect("the files are read");
    assert!(scan.links.is_empty(), "{}", scan.links.join("\n"));
    let files = scan.files;
    let inside: Vec<String> = reach
        .members
        .iter()
        .flat_map(|member| links_in(member).expect("a member's folder reads"))
        .map(|found| {
            format!(
                "a symbolic link inside a member's folder: {}",
                found.display()
            )
        })
        .collect();
    assert!(inside.is_empty(), "{}", inside.join("\n"));
    let scanned: BTreeSet<String> = files.iter().map(|(path, _)| relative(path)).collect();
    let walked: BTreeSet<String> = walked_sources(&root).iter().map(relative).collect();
    let missing: Vec<&String> = walked.difference(&scanned).collect();
    assert!(
        missing.is_empty(),
        "a walk of the checkout finds source that the scan does not read: {missing:?}"
    );
    // What the scan reads and the walk does not find: the files that a build script names outside
    // its own directories, and the ones that a test module of the product's source names.
    let reached: Vec<&String> = scanned.difference(&walked).collect();
    assert_eq!(
        reached,
        [
            "apps/companion/src-tauri/build_push_gateway.rs",
            "apps/companion/src-tauri/build_windows_runtime.rs",
            "crates/kr-controller/tests/net_support/pooled_origin.rs",
            "crates/kr-controller/tests/voice_provider/mod.rs",
            "crates/kr-crypto/build/static_runtime.rs",
            "crates/kr-describe-model/build/guard.rs",
            "crates/kr-plugin-catalogue/tests/support/mod.rs",
            "crates/kr-transport/tests/support/tls.rs",
        ]
    );
    // The files that only a test build reads: the four outside files that a test module names, the
    // modules that `#[cfg(test)] mod tests;` names (three shown: one names an outside file, and two
    // share their file name with a module of a parent directory), and the three files of the client
    // that a test module names (two sync test files and the stand-in proxy). The roots, and the
    // build modules that a build script names, are read by a product build.
    let read_by = |name: &str| {
        files
            .iter()
            .find(|(path, _)| relative(path) == name)
            .map(|(_, only)| *only)
    };
    for name in [
        "crates/kr-controller/src/net/dispatch/tests.rs",
        "crates/kr-controller/tests/net_support/pooled_origin.rs",
        "crates/kr-controller/tests/voice_provider/mod.rs",
        "crates/kr-cli/src/doctor/content/tests.rs",
        "crates/kr-cli/src/doctor/content/redact/tests.rs",
        "crates/kr-client/src/services/sync/tests/bundle.rs",
        "crates/kr-client/src/services/sync/tests/shared.rs",
        "crates/kr-client/src/services/http/connect_proxy.rs",
        "crates/kr-plugin-catalogue/tests/support/mod.rs",
        "crates/kr-transport/tests/support/tls.rs",
    ] {
        assert_eq!(
            read_by(name),
            Some(true),
            "{name} is read by a test build only"
        );
    }
    for name in [
        "apps/companion/src-tauri/build_push_gateway.rs",
        "apps/companion/src-tauri/build_windows_runtime.rs",
        "crates/kr-crypto/build/static_runtime.rs",
        "crates/kr-describe-model/build/guard.rs",
        "crates/kr-ipc/src/lib.rs",
        "crates/kr-worker/src/bin/kr-worker.rs",
    ] {
        assert_eq!(
            read_by(name),
            Some(false),
            "{name} is read by a product build"
        );
    }
}

/// Each form of the metadata and of the module declarations that the scan reads is shown on a
/// sample, and each form it refuses is refused with its own reason.
#[test]
fn each_form_of_the_metadata_and_the_module_declarations_is_read_on_a_sample() {
    let root = Path::new("/r");
    let same = |path: &Path| Ok(path.to_path_buf());
    let metadata = |members: &str, packages: &str| {
        format!(r#"{{"workspace_members":[{members}],"packages":[{packages}]}}"#)
    };
    let package = |id: &str, directory: &str, targets: &str| {
        format!(
            r#"{{"id":"{id}","name":"{id}","manifest_path":"{directory}/Cargo.toml","targets":[{targets}]}}"#
        )
    };
    let target = |kinds: &str, file: &str| {
        let name = Path::new(file)
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("t");
        format!(r#"{{"name":"{name}","kind":[{kinds}],"src_path":"{file}"}}"#)
    };
    let a = "/r/crates/a";
    // Every product kind is a root, a test, a benchmark and an example are not, a build script is
    // one file, a member under `tests` is left out, a package that is not a member is not read, and
    // a directory inside another is read once.
    let targets = [
        target("\"lib\"", &format!("{a}/src/lib.rs")),
        target("\"cdylib\",\"rlib\"", &format!("{a}/src/lib.rs")),
        target("\"bin\"", &format!("{a}/src/bin/x.rs")),
        target("\"bin\"", &format!("{a}/tools/t.rs")),
        target("\"custom-build\"", &format!("{a}/build.rs")),
        target("\"test\"", &format!("{a}/tests/t.rs")),
        target("\"bench\"", &format!("{a}/benches/b.rs")),
        target("\"example\"", &format!("{a}/examples/e.rs")),
    ]
    .join(",");
    let packages = [
        package("a", a, &targets),
        package(
            "t",
            "/r/tests/support/t",
            &target("\"lib\"", "/r/tests/support/t/src/lib.rs"),
        ),
        package(
            "z",
            "/r/crates/z",
            &target("\"weird\"", "/r/crates/z/src/lib.rs"),
        ),
    ]
    .join(",");
    let roots =
        roots_from(&metadata("\"a\",\"t\"", &packages), root, &same).expect("the metadata is read");
    // The two targets of `lib.rs` are two roots (their kinds differ); the reach reads the file once.
    assert_eq!(roots.len(), 5, "{roots:?}");
    assert_eq!(
        reach_from(&roots),
        Reach {
            directories: vec![
                PathBuf::from("/r/crates/a/src"),
                PathBuf::from("/r/crates/a/tools")
            ],
            scripts: vec![PathBuf::from("/r/crates/a/build.rs")],
            roots: vec![
                PathBuf::from("/r/crates/a/build.rs"),
                PathBuf::from("/r/crates/a/src/bin/x.rs"),
                PathBuf::from("/r/crates/a/src/lib.rs"),
                PathBuf::from("/r/crates/a/tools/t.rs"),
            ],
            written: vec![
                PathBuf::from("/r/crates/a/build.rs"),
                PathBuf::from("/r/crates/a/src/bin/x.rs"),
                PathBuf::from("/r/crates/a/src/lib.rs"),
                PathBuf::from("/r/crates/a/tools/t.rs"),
            ],
            members: vec![PathBuf::from("/r/crates/a")],
        }
    );
    let refused = |members: &str, packages: &str| {
        roots_from(&metadata(members, packages), root, &same).expect_err(packages)
    };
    let lib = |file: &str| package("a", a, &target("\"lib\"", file));
    assert!(refused("\"b\"", &lib(&format!("{a}/src/lib.rs"))).contains("has no package record"));
    assert!(refused("", &lib(&format!("{a}/src/lib.rs"))).contains("names no member"));
    assert!(
        refused(
            "\"a\"",
            &package("a", a, &target("\"weird\"", &format!("{a}/src/lib.rs")))
        )
        .contains("a kind that the scan does not know")
    );
    assert!(refused("\"a\"", &lib(&format!("{a}/lib.rs"))).contains("sits in the directory"));
    // A member's procedural macro is refused by the kind of its target, since its output is no file
    // that the scan reads; the same target in a member under `tests` is left out like the rest.
    let macros = |directory: &str| {
        package(
            if directory == a { "a" } else { "t" },
            directory,
            &target("\"proc-macro\"", &format!("{directory}/src/lib.rs")),
        )
    };
    assert!(refused("\"a\"", &macros(a)).contains("a procedural-macro target"));
    let both = [lib(&format!("{a}/src/lib.rs")), macros("/r/tests/t")].join(",");
    assert_eq!(
        roots_from(&metadata("\"a\",\"t\"", &both), root, &same).map(|found| found.len()),
        Ok(1),
        "a procedural macro of a member under tests is skipped"
    );
    assert!(
        refused(
            "\"t\"",
            &package(
                "t",
                "/r/tests/t",
                &target("\"lib\"", "/r/tests/t/src/lib.rs")
            )
        )
        .contains("no product target")
    );
    for text in ["not json", "{}", r#"{"workspace_members":["a"]}"#] {
        assert!(roots_from(text, root, &same).is_err(), "{text}");
    }
    // The module declarations of a file: a `path` attribute names its file, a plain module names
    // none, a declaration says whether it stands in code that only a test build compiles, and a form
    // that cannot be placed is refused by the file's name.
    let script = Path::new("/r/crates/a/build.rs");
    let named = |text: &str| -> Result<Vec<(String, Option<String>, bool)>, String> {
        modules_of(script, &parsed("build.rs", text)).map(|found| {
            found
                .iter()
                .map(|declaration| {
                    (
                        declaration.name.clone(),
                        declaration.path.clone(),
                        declaration.in_test,
                    )
                })
                .collect()
        })
    };
    let guard = |in_test: bool| {
        (
            "guard".to_owned(),
            Some("build/guard.rs".to_owned()),
            in_test,
        )
    };
    let plain = |name: &str, in_test: bool| (name.to_owned(), None, in_test);
    assert_eq!(
        named("#[path = \"build/guard.rs\"] mod guard;"),
        Ok(vec![guard(false)])
    );
    assert_eq!(
        named("#[path = \"build/guard.rs\"] pub(crate) mod guard;"),
        Ok(vec![guard(false)])
    );
    assert_eq!(
        named("#[cfg(unix)] #[path = \"build/guard.rs\"] mod guard;"),
        Ok(vec![guard(false)])
    );
    assert_eq!(
        named("#[cfg(test)] #[path = \"build/guard.rs\"] mod guard;"),
        Ok(vec![guard(true)]),
        "the declaration of an item that a test build compiles says so"
    );
    assert_eq!(named("mod inside { fn a() {} }"), Ok(vec![]));
    assert_eq!(named("mod plain;"), Ok(vec![plain("plain", false)]));
    assert_eq!(
        named("#[cfg(test)] mod plain;"),
        Ok(vec![plain("plain", true)])
    );
    assert_eq!(
        named("struct S { #[cfg(test)] f: u8 }\nmod signal;"),
        Ok(vec![plain("signal", false)]),
        "a module after a field that carries a test attribute is a product module"
    );
    let error = |text: &str| named(text).expect_err(text);
    for text in [
        "#[path = concat!(\"a\", \"b\")] mod x;",
        "#[cfg_attr(unix, path = \"x.rs\")] mod x;",
        "#[path = \"a.rs\"] #[path = \"b.rs\"] mod x;",
        "#[path = \"x.rs\"] fn f() {} mod other;",
        "mod a { #[path = \"x.rs\"] mod x; }",
        "fn a() { #[path = \"x.rs\"] mod x; }",
        "m! { mod x; }",
    ] {
        assert!(
            error(text).starts_with("/r/crates/a/build.rs: "),
            "{text}: {}",
            error(text)
        );
    }
    assert!(error("include!(\"x.rs\");").contains("an include! call"));
    assert!(error("fn a() { mod x; }").contains("declared inside a block"));
    // The files that a product build reads: each root, each file that no declaration names, and each
    // file that a declaration outside test code names in a file that a product build reads.
    let at = |name: &str| PathBuf::from(format!("/r/{name}"));
    let route = |from: &str, to: &str, test_owned: bool| Edge {
        from: at(from),
        to: at(to),
        test_owned,
    };
    let files: BTreeSet<PathBuf> = ["lib.rs", "a.rs", "b.rs", "c.rs", "d.rs", "stray.rs"]
        .iter()
        .map(|name| at(name))
        .collect();
    let roots = [at("lib.rs")];
    let product = |edges: &[Edge]| product_set(&roots, &files, edges);
    let mixed = product(&[
        route("lib.rs", "a.rs", false),
        route("lib.rs", "b.rs", true),
        route("b.rs", "c.rs", false),
        route("a.rs", "d.rs", true),
        route("d.rs", "d.rs", false),
    ]);
    assert!(
        mixed.contains(&at("a.rs")),
        "a product route makes a product file"
    );
    assert!(
        !mixed.contains(&at("b.rs")),
        "a test route makes a test file"
    );
    assert!(
        !mixed.contains(&at("c.rs")),
        "a route out of a test file is a test route"
    );
    assert!(
        !mixed.contains(&at("d.rs")),
        "a file that only itself and a test route name is a test file"
    );
    assert!(
        mixed.contains(&at("stray.rs")),
        "a file that no declaration names is product code"
    );
    assert!(
        product(&[
            route("lib.rs", "a.rs", true),
            route("lib.rs", "a.rs", false)
        ])
        .contains(&at("a.rs")),
        "a file that two routes reach is product when either one is"
    );
    assert!(
        product(&[route("a.rs", "lib.rs", true)]).contains(&at("lib.rs")),
        "a root is product whatever names it"
    );
}

/// A new private temporary folder that holds `files` (a path from the folder, and its text), with its
/// canonical path. The crate's own helper makes the folder with a name that no earlier folder has
/// (a name that is taken is left alone and another is tried) and removes, when it drops, only what
/// it made; the caller keeps the helper alive while it reads the files.
fn tree(files: &[(&str, &str)]) -> (kr_ipc::testing::PrivateTempDir, PathBuf) {
    let scratch = kr_ipc::testing::PrivateTempDir::create();
    for (name, text) in files {
        let path = scratch.path().join(name);
        std::fs::create_dir_all(path.parent().expect("a folder")).expect("a folder");
        std::fs::write(&path, text).expect("a file");
    }
    let folder = scratch
        .path()
        .canonicalize()
        .expect("the scratch folder resolves");
    (scratch, folder)
}

/// What `scanned_files` reads in a private temporary tree of `files`, each file by its path from the tree with
/// whether only a test build reads it; `roots` are the target roots and `directories` the folders
/// that are read whole, both by their path from the tree.
fn read_tree(
    files: &[(&str, &str)],
    roots: &[&str],
    directories: &[&str],
) -> Result<BTreeMap<String, bool>, String> {
    let (_scratch, folder) = tree(files);
    let reach = Reach {
        directories: directories.iter().map(|name| folder.join(name)).collect(),
        scripts: Vec::new(),
        roots: roots.iter().map(|name| folder.join(name)).collect(),
        written: roots.iter().map(|name| folder.join(name)).collect(),
        members: Vec::new(),
    };
    scanned_files(&folder, &reach).and_then(|read| {
        if let Some(link) = read.links.first() {
            return Err(link.clone());
        }
        Ok(read
            .files
            .into_iter()
            .map(|(path, only)| {
                let name = path.strip_prefix(&folder).expect("a file of the tree");
                (name.to_string_lossy().into_owned(), only)
            })
            .collect())
    })
}

/// The class of the file `name` (a path from the tree) in a scan: `Some(true)` when only a test build
/// reads it, `Some(false)` when a product build does, `None` when the scan does not read it, and the
/// scan's own error when it failed.
fn class(
    read: &Result<BTreeMap<String, bool>, String>,
    name: &str,
) -> Result<Option<bool>, String> {
    read.as_ref()
        .map(|files| files.get(name).copied())
        .map_err(Clone::clone)
}

/// The files that the scan knows, by canonical path, each with whether only a test build reads it. A
/// file that two scan keys name by different routes is product code when either route is.
fn known_of(scan: &Scan) -> Result<BTreeMap<PathBuf, bool>, String> {
    let mut known: BTreeMap<PathBuf, bool> = BTreeMap::new();
    for (path, only) in &scan.files {
        known
            .entry(canonicalised(path)?)
            .and_modify(|found| *found = *found && *only)
            .or_insert(*only);
    }
    Ok(known)
}

/// What the comparison of a record with the scan needs: the checkout, its targets, what the scan
/// knows (canonical path to whether only a test build reads it), the family package's folder, the
/// pinned list, the unbuilt list and the symbolic links that the scan found on a source route.
struct Gate<'a> {
    root: &'a Path,
    roots: &'a [Root],
    known: &'a BTreeMap<PathBuf, bool>,
    family: &'a Path,
    pins: &'a [Pin],
    unbuilt: &'a [(&'a str, &'a str, &'a str)],
    links: &'a [String],
}

/// Compares the records of the slices that `switch` names (a comma list of `host` and `windows`),
/// each the file `<slice>.json` in `folder`: the line that the case prints and the problems. A
/// slice with no readable record, an unfinished one, a wrong identity and every problem of the
/// comparison are problems; an unknown slice name is one too. The links that the scan found on a
/// source route are problems, and the line counts them.
fn gate_problems(gate: &Gate, switch: &str, folder: &Path) -> (String, Vec<String>) {
    let mut problems = Vec::new();
    let mut compared = Vec::new();
    let (mut units, mut names) = ((0, 0), Vec::new());
    for name in switch.split(',') {
        if !["host", "windows"].contains(&name) {
            problems.push(format!(
                "the switch names a slice that is not known: {name}"
            ));
            continue;
        }
        let path = folder.join(format!("{name}.json"));
        let (Ok(text), Ok(modified)) = (
            std::fs::read_to_string(&path),
            std::fs::metadata(&path).and_then(|found| found.modified()),
        ) else {
            problems.push(format!("the record {} does not read", path.display()));
            continue;
        };
        let read = |path: &Path| std::fs::read_to_string(path).ok();
        match units_of(&text, gate.roots, gate.root, &canonicalised, &read) {
            Err(error) => problems.push(format!("{name}: {error}")),
            Ok(record) => {
                names.push(name);
                units.0 += record.units.iter().filter(|unit| !unit.test).count();
                units.1 += record.units.iter().filter(|unit| unit.test).count();
                problems.extend(slice_problems(name, &record, gate.family));
                problems.extend(family_problems(gate.root, gate.family, &record));
                if name == "host" {
                    problems.extend(unbuilt_problems(gate.roots, &record, gate.unbuilt));
                }
                let found = compiled_problems(gate.root, &record, gate.known, gate.pins, modified);
                problems.extend(found.problems.iter().map(|each| format!("{name}: {each}")));
                compared.push(found);
            }
        }
    }
    let each: Vec<&Compared> = compared.iter().collect();
    problems.extend(pin_problems(gate.pins, &each));
    problems.extend(gate.links.iter().cloned());
    let total = |count: fn(&Compared) -> usize| compared.iter().map(count).sum::<usize>();
    let line = format!(
        "compiled reach: slices={} units={}+{} files={} read_tokens={} pinned={} generated={} linter_inputs={} unread_in_tests={} problems={}",
        names.join(","),
        units.0,
        units.1,
        total(|found| found.files),
        total(|found| found.read_tokens),
        total(|found| found.pinned),
        total(|found| found.generated),
        total(|found| found.linter_inputs),
        total(|found| found.unread_in_tests),
        problems.len()
    );
    (line, problems)
}

/// The compiler's own list of files for each product unit is compared with what the scan reads
/// (the real checkout, with the records that a job made). The switch `KR_REQUIRE_COMPILER_RECORDS`
/// names the slices, `host` and `windows`, whose records `<slice>.json` stand in the folder
/// `KR_COMPILER_RECORDS`; with no switch the case prints that it did not run, and passes.
#[test]
fn every_file_that_the_compiler_lists_for_a_product_unit_is_read_by_the_scan() {
    let Ok(switch) = std::env::var("KR_REQUIRE_COMPILER_RECORDS") else {
        println!("compiled reach: skipped, because KR_REQUIRE_COMPILER_RECORDS is not set");
        return;
    };
    let folder = PathBuf::from(
        std::env::var("KR_COMPILER_RECORDS").expect("KR_COMPILER_RECORDS names the folder"),
    );
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("the root resolves");
    let roots = roots_from(
        &metadata_of(&root).expect("the metadata is read"),
        &root,
        &canonicalised,
    )
    .expect("the members are read");
    let scan = scanned_files(&root, &reach_from(&roots)).expect("the files are read");
    let known = known_of(&scan).expect("the scanned files resolve");
    let family = root.join("crates/kr-ipc");
    let pins = data_files();
    let gate = Gate {
        root: &root,
        roots: &roots,
        known: &known,
        family: &family,
        pins: &pins,
        unbuilt: &UNBUILT,
        links: &scan.links,
    };
    let (line, problems) = gate_problems(&gate, &switch, &folder);
    println!("{line}");
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// A dependency file and a record are read by their shapes, and each shape that cannot be read is an
/// error that names what is wrong.
#[test]
fn a_dependency_file_and_a_record_are_read_by_their_shapes() {
    assert_eq!(
        dep_sources(
            "a.d: x.rs y\\ z.rs\n\na.rmeta: x.rs y\\ z.rs\n\nx.rs:\ny\\ z.rs:\n# env-dep:X=1\n"
        ),
        Ok(vec!["x.rs".to_owned(), "y z.rs".to_owned()])
    );
    for (text, wanted) in [
        ("a.d: x.rs\na.rmeta: y.rs\nx.rs:\n", "different lists"),
        (
            "a.d: x.rs\na.rmeta: x.rs\nx.rs:\nz.rs:\n",
            "do not name its sources",
        ),
        (
            "a.d: x.rs\na.rmeta: x.rs\nz.rs:\n",
            "do not name its sources",
        ),
        ("a.d: x.rs\nx.rs:\nwhat is this\n", "no known shape"),
        ("x.rs:\n", "no rule with sources"),
    ] {
        let error = dep_sources(text).expect_err(text);
        assert!(error.contains(wanted), "{text}: {error}");
    }
    let (_scratch, folder) = tree(&[
        ("crates/a/src/lib.rs", ""),
        ("crates/a/src/x.rs", ""),
        ("crates/a/build.rs", ""),
        ("target/debug/out/gen.rs", ""),
    ]);
    let at = |name: &str| folder.join(name).display().to_string();
    let metadata = format!(
        r#"{{"workspace_members":["a"],"packages":[{{"id":"a","name":"alpha","manifest_path":"{}","targets":[
        {{"name":"a","kind":["lib"],"src_path":"{}"}},
        {{"name":"build-script-build","kind":["custom-build"],"src_path":"{}"}}]}}]}}"#,
        at("crates/a/Cargo.toml"),
        at("crates/a/src/lib.rs"),
        at("crates/a/build.rs")
    );
    let roots = roots_from(&metadata, &folder, &canonicalised).expect("the metadata is read");
    let deps = at("target/debug/deps");
    let list = format!("{} {}", at("crates/a/src/lib.rs"), "crates/a/src/x.rs");
    let rules = |names: &str| {
        let empty: String = list.split(' ').map(|path| format!("{path}:\n")).collect();
        format!("{names}: {list}\n\n{names}2: {list}\n\n{empty}")
    };
    let lib_d = rules("liba");
    let script_d = format!(
        "x: {}\n{}:\n",
        at("crates/a/build.rs"),
        at("crates/a/build.rs")
    );
    let no_root_d = format!("x: {x}\n{x}:\n", x = at("crates/a/src/x.rs"));
    let gone_d = format!(
        "x: {l} crates/a/src/gone.rs\n\n{l}:\ncrates/a/src/gone.rs:\n",
        l = at("crates/a/src/lib.rs")
    );
    let read = |path: &Path| match path.to_string_lossy().rsplit('/').next() {
        Some("a-h1.d") => Some(lib_d.clone()),
        Some("a-h3.d") => Some(no_root_d.clone()),
        Some("a-h4.d") => Some(gone_d.clone()),
        Some("build_script_build-h2.d") => Some(script_d.clone()),
        _ => None,
    };
    let artifact = |name: &str, kind: &str, src: &str, test: bool, out: &str| {
        format!(
            r#"{{"reason":"compiler-artifact","package_id":"a","manifest_path":"{}","target":{{"name":"{name}","kind":["{kind}"],"src_path":"{}"}},"profile":{{"test":{test}}},"filenames":["{out}"]}}"#,
            at("crates/a/Cargo.toml"),
            at(src)
        )
    };
    let lib = artifact(
        "a",
        "lib",
        "crates/a/src/lib.rs",
        false,
        &format!("{deps}/liba-h1.rmeta"),
    );
    let script = artifact(
        "build-script-build",
        "custom-build",
        "crates/a/build.rs",
        false,
        &at("target/debug/build/a-h2/build-script-build"),
    );
    let executed = format!(
        r#"{{"reason":"build-script-executed","package_id":"a","cfgs":["unix"],"out_dir":"{}"}}"#,
        at("target/debug/out")
    );
    let done = r#"{"reason":"build-finished","success":true}"#;
    let record = |lines: &[&str]| {
        units_of(
            &format!("{}\nnot a message\n", lines.join("\n")),
            &roots,
            &folder,
            &canonicalised,
            &read,
        )
    };
    let found = record(&[&script, &lib, &executed, done]).expect("the record is read");
    assert_eq!(found.units.len(), 2);
    let unit = found
        .units
        .iter()
        .find(|unit| unit.name == "a")
        .expect("the library");
    assert_eq!(
        unit.files,
        [
            folder.join("crates/a/src/lib.rs"),
            folder.join("crates/a/src/x.rs")
        ],
        "a relative path is made canonical from the root"
    );
    assert_eq!(found.out_dirs.len(), 1);
    assert_eq!(found.out_dirs[0].0, "alpha");
    for (lines, wanted) in [
        (vec![lib.as_str(), executed.as_str()], "0 build-finished"),
        (vec![lib.as_str(), done, done], "2 build-finished"),
        (
            vec![
                lib.as_str(),
                r#"{"reason":"build-finished","success":false}"#,
            ],
            "did not finish",
        ),
        (vec![lib.as_str(), "{ not json", done], "not JSON"),
        (vec![done], "no unit of a member"),
    ] {
        let error = record(&lines).expect_err(wanted);
        assert!(error.contains(wanted), "{wanted}: {error}");
    }
    let other = artifact(
        "b",
        "lib",
        "crates/a/src/lib.rs",
        false,
        &format!("{deps}/libb-h1.rmeta"),
    );
    assert!(
        record(&[&other, done])
            .expect_err("no target")
            .contains("matches no target")
    );
    let lost = artifact(
        "a",
        "lib",
        "crates/a/src/lib.rs",
        false,
        &format!("{deps}/liba-h9.rmeta"),
    );
    assert!(
        record(&[&lost, done])
            .expect_err("no .d")
            .contains("0 dependency files")
    );
    // A dependency file that does not list the unit's root file, and one that lists a path that
    // does not resolve, are each an error, and the second names the unit.
    let no_root = artifact(
        "a",
        "lib",
        "crates/a/src/lib.rs",
        false,
        &format!("{deps}/liba-h3.rmeta"),
    );
    assert!(
        record(&[&no_root, done])
            .expect_err("no root file")
            .contains("does not list its root file")
    );
    let gone = artifact(
        "a",
        "lib",
        "crates/a/src/lib.rs",
        false,
        &format!("{deps}/liba-h4.rmeta"),
    );
    let error = record(&[&gone, done]).expect_err("an unresolved path");
    assert!(
        error.contains("the dependency file of the unit a")
            && error.contains("gone.rs does not resolve"),
        "{error}"
    );
    let unit_test = artifact(
        "a",
        "lib",
        "crates/a/src/lib.rs",
        true,
        &format!("{deps}/liba-h1.rmeta"),
    );
    let both = record(&[&lib, &unit_test, done]).expect("a unit test is a unit too");
    assert_eq!(both.units.iter().filter(|unit| unit.test).count(), 1);
    // The gate: the slices that the switch names are read from the folder, and a missing, an
    // unfinished and a misplaced record are each a problem.
    let write = |name: &str, text: &str| {
        let path = folder.join(name);
        std::fs::create_dir_all(path.parent().expect("a folder")).expect("a folder");
        std::fs::write(path, text).expect("a file");
    };
    let windows_deps = at("target/x86_64-pc-windows-gnu/debug/deps");
    write("target/debug/deps/a-h1.d", &lib_d);
    write("target/x86_64-pc-windows-gnu/debug/deps/a-h1.d", &lib_d);
    write("target/debug/build/a-h2/build_script_build-h2.d", &script_d);
    let windows_lib = artifact(
        "a",
        "lib",
        "crates/a/src/lib.rs",
        false,
        &format!("{windows_deps}/liba-h1.rmeta"),
    );
    let host_record = [script.as_str(), lib.as_str(), executed.as_str(), done].join("\n");
    let windows_record = [script.as_str(), windows_lib.as_str(), done].join("\n");
    write("records/host.json", &host_record);
    write("records/windows.json", &windows_record);
    write("wrong/host.json", &windows_record);
    write("wrong/windows.json", &host_record);
    write(
        "unfinished/host.json",
        &format!("{lib}\n{{\"reason\":\"build-finished\",\"success\":false}}"),
    );
    let scan: BTreeMap<PathBuf, bool> = [
        "crates/a/src/lib.rs",
        "crates/a/src/x.rs",
        "crates/a/build.rs",
    ]
    .iter()
    .map(|name| (folder.join(name), false))
    .collect();
    let family = folder.join("crates/a");
    let run = |family: &Path, switch: &str, name: &str| {
        let gate = Gate {
            root: &folder,
            roots: &roots,
            known: &scan,
            family,
            pins: &[],
            unbuilt: &[],
            links: &[],
        };
        gate_problems(&gate, switch, &folder.join(name))
    };
    let (line, problems) = run(&family, "host,windows", "records");
    assert!(problems.is_empty(), "{problems:?}");
    assert!(
        line.contains("slices=host,windows") && line.contains("problems=0"),
        "{line}"
    );
    let (line, problems) = run(&family, "host,windows", "wrong");
    let all = problems.join("\n");
    assert!(
        all.contains("host record has a x86_64-pc-windows-gnu folder"),
        "{all}"
    );
    assert!(
        all.contains("windows record has no x86_64-pc-windows-gnu folder"),
        "{all}"
    );
    assert!(!line.contains("problems=0"), "{line}");
    let (_, problems) = run(&family, "windows", "unfinished");
    assert!(
        problems
            .iter()
            .any(|each| each.contains("windows.json does not read")),
        "{problems:?}"
    );
    let (_, problems) = run(&family, "host", "unfinished");
    assert!(
        problems
            .iter()
            .any(|each| each.contains("did not finish with success")),
        "{problems:?}"
    );
    let (_, problems) = run(&family, "linux", "records");
    assert!(
        problems
            .iter()
            .any(|each| each.contains("not known: linux")),
        "{problems:?}"
    );
    let (_, problems) = run(&folder.join("crates/other"), "host", "records");
    assert!(
        problems
            .iter()
            .any(|each| each.contains("no product unit of the family package")),
        "{problems:?}"
    );
    // A link that the scan found is a problem, and the printed line counts it.
    let found_links = [link_on_route(Path::new("shared/hop"))];
    let gate = Gate {
        root: &folder,
        roots: &roots,
        known: &scan,
        family: &family,
        pins: &[],
        unbuilt: &[],
        links: &found_links,
    };
    let (line, problems) = gate_problems(&gate, "host,windows", &folder.join("records"));
    assert!(!line.contains("problems=0"), "{line}");
    assert!(
        problems
            .iter()
            .any(|each| each.contains("a symbolic link on a source route")),
        "{problems:?}"
    );
}

/// Each file that a unit lists is judged in the order of the rule: the linter's manifest, a file of
/// a build script's output folder, a file the scan knows, a `.rs` it does not know, every other file
/// read as code, and a refusal accepted only by a pin of the right bytes.
#[test]
fn a_listed_file_is_product_code_until_it_has_been_read() {
    let call = "fn f() { rustix::process::setsid(); }";
    let (_scratch, folder) = tree(&[
        ("crates/a/src/lib.rs", ""),
        ("crates/a/src/t.rs", ""),
        ("crates/a/src/stray.rs", ""),
        ("data/call.inc", call),
        ("data/plain.json", "{\"a\": 1}"),
        ("data/skill.md", "---\nname: x\n---\n"),
        ("data/word.txt", "calls setsid() here"),
        (
            "data/cfgtest.inc",
            "#[cfg(test)] fn t() { rustix::process::setsid(); }",
        ),
        (
            "data/refused.inc",
            "fn a() { rustix::process::setsid(/*ERROR*/); }",
        ),
        ("target/out/known.rs", ""),
        ("target/out/push.txt", "\u{1f}a\u{1f}\u{1f}"),
        ("target/out/gen.rs", call),
        ("Cargo.toml", "[package]\nname = \"x\n"),
        ("clippy.toml", "msrv = \"1.97.1\"\n"),
    ]);
    let (_other, outside) = tree(&[("live.inc", call), ("data.bin", "\"unended")]);
    let scan: BTreeMap<PathBuf, bool> = [
        ("crates/a/src/lib.rs", false),
        ("crates/a/src/t.rs", true),
        ("target/out/known.rs", false),
    ]
    .iter()
    .map(|(name, only)| (folder.join(name), *only))
    .collect();
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
    let path_of = |name: &str| {
        if let Some(rest) = name.strip_prefix("outside/") {
            outside.join(rest)
        } else {
            folder.join(name)
        }
    };
    let run = |units: &[(bool, &[&str])], pins: &[(&str, Option<String>)], modified| {
        let record = Record {
            units: units
                .iter()
                .map(|(test, names)| Unit {
                    package: folder.join("crates/a"),
                    name: "a".to_owned(),
                    kinds: vec!["lib".to_owned()],
                    root: folder.join("crates/a/src/lib.rs"),
                    test: *test,
                    files: names.iter().map(|name| path_of(name)).collect(),
                    outputs: Vec::new(),
                })
                .collect(),
            out_dirs: vec![("alpha".to_owned(), folder.join("target/out"))],
            test_cfgs: Vec::new(),
        };
        let pins: Vec<Pin> = pins
            .iter()
            .map(|(key, sha256)| Pin {
                key: (*key).to_owned(),
                sha256: sha256.clone(),
                reason: String::new(),
            })
            .collect();
        // A text that lexes and does not parse is read, never a panic of the reader.
        let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            compiled_problems(&folder, &record, &scan, &pins, modified)
        }));
        assert!(ended.is_ok(), "the reader panicked on a listed file");
        ended.unwrap_or_default()
    };
    let hash = |name: &str| Some(sha256_hex(&std::fs::read(path_of(name)).expect("a file")));
    let has =
        |found: &Compared, needle: &str| found.problems.iter().any(|each| each.contains(needle));
    let everything: &[&str] = &[
        "crates/a/src/lib.rs",
        "crates/a/src/t.rs",
        "crates/a/src/stray.rs",
        "data/call.inc",
        "data/plain.json",
        "data/skill.md",
        "data/cfgtest.inc",
        "data/refused.inc",
        "target/out/push.txt",
        "target/out/gen.rs",
        "Cargo.toml",
        "clippy.toml",
        "outside/live.inc",
        "outside/data.bin",
    ];
    let found = run(&[(false, everything)], &[], later);
    for needle in [
        "crates/a/src/t.rs is compiled in a product build and read by the scan as test-only",
        "crates/a/src/stray.rs is compiled in a product build and not read by the scan",
        "data/call.inc: a product build reads it as code",
        "data/cfgtest.inc: a product build reads it as code",
        "data/refused.inc is compiled in a product build and cannot be read as code",
        "data/skill.md is compiled in a product build and cannot be read as code",
        "a member compiles a generated file: out:alpha/push.txt",
        "a member compiles a generated file: out:alpha/gen.rs",
        "gen.rs: a product build reads it as code",
        "live.inc: a product build reads it as code",
        "data.bin is compiled in a product build and cannot be read as code",
    ] {
        assert!(has(&found, needle), "{needle}: {:?}", found.problems);
    }
    for quiet in ["plain.json", "lib.rs is", "Cargo.toml", "clippy.toml"] {
        assert!(!has(&found, quiet), "{quiet}: {:?}", found.problems);
    }
    assert_eq!(
        (found.linter_inputs, found.generated, found.unread_in_tests),
        (1, 2, 0),
        "the manifest is skipped beside clippy.toml"
    );
    // A pin of the right bytes accepts a refusal and a generated file, but the generated file that
    // reads is read as code too; a pin of other bytes, or none, does not.
    let pins = [
        ("data/skill.md", hash("data/skill.md")),
        ("out:alpha/push.txt", hash("target/out/push.txt")),
        ("out:alpha/gen.rs", hash("target/out/gen.rs")),
    ];
    let found = run(&[(false, everything)], &pins, later);
    assert!(!has(&found, "skill.md"), "{:?}", found.problems);
    assert!(!has(&found, "push.txt"), "{:?}", found.problems);
    assert!(has(&found, "gen.rs: a product build reads it as code"));
    assert!(!has(&found, "a member compiles a generated file"));
    assert_eq!(found.used.len(), 3);
    // A pin on an ordinary file that reads does not stop the read: its call is still a site.
    let found = run(
        &[(false, everything)],
        &[("data/call.inc", hash("data/call.inc"))],
        later,
    );
    assert!(has(
        &found,
        "data/call.inc: a product build reads it as code"
    ));
    assert_eq!(found.used.len(), 1);
    // A generated file that the scan knows is still a generated file, whatever the scan says of it.
    let found = run(&[(false, &["target/out/known.rs"])], &[], later);
    assert!(has(
        &found,
        "a member compiles a generated file: out:alpha/known.rs"
    ));
    let wrong = [("data/skill.md", Some("00".to_owned()))];
    assert!(has(
        &run(&[(false, everything)], &wrong, later),
        "changed since it was judged"
    ));
    let bare = [("data/skill.md", None)];
    assert!(has(
        &run(&[(false, everything)], &bare, later),
        "has no hash"
    ));
    // A generated file is pinned by its key alone: its bytes follow the build's environment (the
    // push record is written from an environment variable), so no hash can stand for it.
    let found = run(
        &[(false, everything)],
        &[("out:alpha/push.txt", None)],
        later,
    );
    assert!(!has(&found, "push.txt"), "{:?}", found.problems);
    assert_eq!(found.used.len(), 1);
    // A test build: a refusal is counted and is no problem, a call is a site, an unknown `.rs` is a
    // problem unless a pin names it (with no hash).
    let test_list: &[&str] = &[
        "crates/a/src/stray.rs",
        "data/skill.md",
        "data/call.inc",
        "crates/a/src/t.rs",
    ];
    let found = run(&[(true, test_list)], &[], later);
    assert!(has(
        &found,
        "stray.rs is compiled in a test build and not read by the scan"
    ));
    assert!(has(&found, "data/call.inc: a test build reads it as code"));
    assert!(
        !has(&found, "skill.md") && !has(&found, "t.rs is"),
        "{:?}",
        found.problems
    );
    assert_eq!(found.unread_in_tests, 1);
    let found = run(
        &[(true, test_list)],
        &[("crates/a/src/stray.rs", None)],
        later,
    );
    assert!(!has(&found, "stray.rs"), "{:?}", found.problems);
    // The manifest without clippy.toml in the unit is read, and does not lex.
    let found = run(&[(false, &["Cargo.toml"])], &[], later);
    assert!(has(
        &found,
        "Cargo.toml is compiled in a product build and cannot be read as code"
    ));
    assert_eq!(found.linter_inputs, 0);
    // A file newer than the record is a problem, an older or an equal one is none.
    let found = run(&[(false, &["data/plain.json"])], &[], std::time::UNIX_EPOCH);
    assert!(has(
        &found,
        "data/plain.json changed after the record was made"
    ));
    assert!(
        run(&[(false, &["data/plain.json"])], &[], later)
            .problems
            .is_empty()
    );
    // The pinned list as a whole: a pin that no record lists, a key twice, a pinned file that holds
    // a word of the scan.
    let found = run(
        &[(false, &["data/skill.md"])],
        &[("data/skill.md", hash("data/skill.md"))],
        later,
    );
    let pin = |key: &str| Pin {
        key: key.to_owned(),
        sha256: None,
        reason: String::new(),
    };
    let stale = pin_problems(&[pin("data/skill.md"), pin("gone.txt")], &[&found]);
    assert_eq!(stale, ["a pin that no record lists: gone.txt"]);
    let twice = pin_problems(&[pin("data/skill.md"), pin("data/skill.md")], &[&found]);
    assert!(
        twice.iter().any(|each| each.contains("stands twice")),
        "{twice:?}"
    );
    assert_eq!(
        pinned_words(b"call setsid() and libc::fork and a.fork() and daemon"),
        ["setsid", "fork"]
    );
    // White space, a comment (line or nested block) or a raw name after the `::` changes nothing
    // for the compiler, so none hides the word; a comment that holds the word is no path.
    assert_eq!(
        pinned_words(
            b"libc:: fork() libc::/*c*/daemon() libc::r#fork() libc::// c\ndaemon() libc::/* a /* b */ c */fork()"
        ),
        ["fork", "daemon", "fork", "daemon", "fork"]
    );
    assert!(pinned_words(b"fork() daemon() r#fork(); x::forks(); y::/* fork */z()").is_empty());
    // The pinned bytes of a file that only a test build lists are not searched for a word of the
    // scan, those of a file that a product unit lists are.
    let test_only = run(
        &[(true, &["data/word.txt"])],
        &[("data/word.txt", None)],
        later,
    );
    assert_eq!(
        pin_problems(&[pin("data/word.txt")], &[&test_only]),
        Vec::<String>::new()
    );
    let product_pinned = run(
        &[(false, &["data/word.txt"])],
        &[("data/word.txt", hash("data/word.txt"))],
        later,
    );
    assert!(
        pin_problems(&[pin("data/word.txt")], &[&product_pinned])
            .iter()
            .any(|each| each.contains("hold the word setsid"))
    );
    let mut holding = Compared::default();
    holding
        .pinned_bytes
        .push(("k".to_owned(), b"uses TIOCSCTTY".to_vec()));
    assert_eq!(
        pin_problems(&[], &[&holding]),
        ["the pinned bytes of k hold the word TIOCSCTTY"]
    );
}

/// The linter's manifest is skipped only in a unit that lists the clippy file that applies to its
/// package: the package's own `clippy.toml` where it has one, the root's otherwise. A member's own
/// manifest is never skipped.
#[test]
fn the_linters_manifest_is_skipped_only_beside_the_clippy_file_of_its_package() {
    let (_scratch, folder) = tree(&[
        ("Cargo.toml", "[package]\nname = \"x\n"),
        ("clippy.toml", "msrv = \"1.97.1\"\n"),
        ("crates/a/Cargo.toml", "[package]\nname = \"a\n"),
        ("crates/a/clippy.toml", "msrv = \"1.97.1\"\n"),
        ("crates/b/Cargo.toml", "[package]\nname = \"b\n"),
    ]);
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
    let run = |package: &str, names: &[&str]| {
        let record = Record {
            units: vec![Unit {
                package: folder.join(package),
                name: "p".to_owned(),
                kinds: vec!["lib".to_owned()],
                root: folder.join(package).join("src/lib.rs"),
                test: false,
                files: names.iter().map(|name| folder.join(name)).collect(),
                outputs: Vec::new(),
            }],
            out_dirs: Vec::new(),
            test_cfgs: Vec::new(),
        };
        compiled_problems(&folder, &record, &BTreeMap::new(), &[], later)
    };
    let refused = |found: &Compared, name: &str| {
        found.problems.iter().any(|each| {
            each.contains(&format!(
                "{name} is compiled in a product build and cannot be read as code"
            ))
        })
    };
    // A package with no file of its own: the root's pair.
    let found = run("crates/b", &["Cargo.toml", "clippy.toml"]);
    assert_eq!(
        (found.linter_inputs, found.problems.len()),
        (1, 0),
        "{:?}",
        found.problems
    );
    // A package with its own file: the root's manifest and that file.
    let found = run("crates/a", &["Cargo.toml", "crates/a/clippy.toml"]);
    assert_eq!(
        (found.linter_inputs, found.problems.len()),
        (1, 0),
        "{:?}",
        found.problems
    );
    // The root's file is not the file of that package: the manifest is read, and it does not lex.
    let found = run("crates/a", &["Cargo.toml", "clippy.toml"]);
    assert!(refused(&found, "Cargo.toml"), "{:?}", found.problems);
    assert_eq!(found.linter_inputs, 0);
    // A member's own manifest is read, whatever clippy file stands beside it.
    let found = run("crates/a", &["crates/a/Cargo.toml", "crates/a/clippy.toml"]);
    assert!(
        refused(&found, "crates/a/Cargo.toml"),
        "{:?}",
        found.problems
    );
    let found = run("crates/b", &["crates/b/Cargo.toml", "clippy.toml"]);
    assert!(
        refused(&found, "crates/b/Cargo.toml"),
        "{:?}",
        found.problems
    );
    assert_eq!(found.linter_inputs, 0);
}

/// A tree of `files` and of symbolic links (a path from the tree and the text of the link's target),
/// and what `scanned_files` makes of it for `written` (the roots as the metadata writes them), the
/// canonical `roots` and the `directories` read whole, all by their path from the tree: the links
/// that it reports on a route (the folder's own name left out) and the files that it read.
#[cfg(unix)]
fn route_links(
    files: &[(&str, &str)],
    links: &[(&str, &str)],
    written: &[&str],
    roots: &[&str],
    directories: &[&str],
) -> Result<(Vec<String>, Vec<String>), String> {
    let (_scratch, folder) = tree(files);
    for (name, target) in links {
        let path = folder.join(name);
        std::fs::create_dir_all(path.parent().expect("a folder")).expect("a folder");
        std::os::unix::fs::symlink(target, &path).expect("a link");
    }
    let reach = Reach {
        directories: directories.iter().map(|name| folder.join(name)).collect(),
        scripts: Vec::new(),
        roots: roots.iter().map(|name| folder.join(name)).collect(),
        written: written.iter().map(|name| folder.join(name)).collect(),
        members: Vec::new(),
    };
    let shown = folder.display().to_string();
    scanned_files(&folder, &reach).map(|scan| {
        let read = scan
            .files
            .iter()
            .map(|(path, _)| {
                let name = path.strip_prefix(&folder).expect("a file of the tree");
                name.to_string_lossy().into_owned()
            })
            .collect();
        (
            scan.links
                .iter()
                .map(|link| link.replace(&shown, ""))
                .collect(),
            read,
        )
    })
}

/// A symbolic link on a route to a file is reported by its route, in every slice: the scan goes on
/// reading, so a comparison still gets its files, and the production scan fails on the report.
#[cfg(unix)]
#[test]
fn a_symbolic_link_on_a_source_route_is_reported_by_its_route() {
    let on = |path: &str| vec![format!("a symbolic link on a source route: {path}")];
    let reported = |files: &[(&str, &str)],
                    links: &[(&str, &str)],
                    written: &[&str],
                    roots: &[&str],
                    directories: &[&str]| {
        route_links(files, links, written, roots, directories).map(|(found, _)| found)
    };
    // (a) A `path` route from a module that only macOS builds, out of every member's folder, to a
    // file that is a link.
    assert_eq!(
        reported(
            &[
                (
                    "src/lib.rs",
                    "#[cfg(target_os = \"macos\")]\n#[path = \"../shared/alias/entry.inc\"]\nmod entry;\n"
                ),
                ("shared/real/entry.inc", ""),
            ],
            &[("shared/alias/entry.inc", "../real/entry.inc")],
            &["src/lib.rs"],
            &["src/lib.rs"],
            &["src"],
        ),
        Ok(on("/shared/alias/entry.inc"))
    );
    // (b) A link as a prefix of a root's written path.
    assert_eq!(
        reported(
            &[("real/lib.rs", "")],
            &[("alias", "real")],
            &["alias/lib.rs"],
            &["real/lib.rs"],
            &[],
        ),
        Ok(on("/alias"))
    );
    // (c) A route through a folder that the walk skips by its name, with a link inside it.
    assert_eq!(
        reported(
            &[
                (
                    "src/lib.rs",
                    "#[path = \"../target/x/entry.inc\"] mod entry;"
                ),
                ("real/entry.inc", ""),
            ],
            &[("target/x/entry.inc", "../../real/entry.inc")],
            &["src/lib.rs"],
            &["src/lib.rs"],
            &["src"],
        ),
        Ok(on("/target/x/entry.inc"))
    );
    // (g) The file of a plain module, in the folder of a file that a `path` route names, is a link.
    assert_eq!(
        reported(
            &[
                ("src/lib.rs", "#[path = \"../shared/entry.inc\"] mod entry;"),
                ("shared/entry.inc", "mod live;"),
                ("real/live.rs", ""),
            ],
            &[("shared/live.rs", "../real/live.rs")],
            &["src/lib.rs"],
            &["src/lib.rs"],
            &["src"],
        ),
        Ok(on("/shared/live.rs"))
    );
    // (h) The written route `shared/hop/../entry.inc`: reduced by hand it is the regular decoy
    // `shared/entry.inc`, but the folder `hop` is a link, and the file system takes the route
    // through `other/nested` and the link `other/entry.inc` to `real/entry.inc`.
    assert_eq!(
        reported(
            &[
                (
                    "src/lib.rs",
                    "#[path = \"../shared/hop/../entry.inc\"] mod entry;"
                ),
                ("other/nested/keep", ""),
                ("real/entry.inc", ""),
                ("shared/entry.inc", ""),
            ],
            &[
                ("shared/hop", "../other/nested"),
                ("other/entry.inc", "../real/entry.inc")
            ],
            &["src/lib.rs"],
            &["src/lib.rs"],
            &["src"],
        ),
        Ok(on("/shared/hop"))
    );
    // (f) No link, no report; and the files are read all the same when there is one.
    assert_eq!(
        route_links(
            &[("src/lib.rs", "mod a;"), ("src/a.rs", "")],
            &[],
            &["src/lib.rs"],
            &["src/lib.rs"],
            &["src"],
        ),
        Ok((vec![], vec!["src/a.rs".to_owned(), "src/lib.rs".to_owned()]))
    );
    let (found, read) = route_links(
        &[("real/lib.rs", "mod a;"), ("real/a.rs", "")],
        &[("alias", "real")],
        &["alias/lib.rs"],
        &["real/lib.rs"],
        &[],
    )
    .expect("a link is reported, not an error");
    assert_eq!(found, on("/alias"));
    assert_eq!(read, ["real/a.rs", "real/lib.rs"]);
    // (d, e) The member walk reports a file link and a folder link (to a sibling folder, never an
    // ancestor) inside a member's folder, and skips the folders of built output by their names.
    let (_scratch, folder) = tree(&[
        ("m/src/lib.rs", ""),
        ("m/real/x.rs", ""),
        ("m/target/y.rs", ""),
    ]);
    for (name, target) in [
        ("m/src/file.rs", "lib.rs"),
        ("m/sibling", "real"),
        ("m/target/link", "../src"),
    ] {
        std::os::unix::fs::symlink(target, folder.join(name)).expect("a link");
    }
    let names: Vec<String> = links_in(&folder.join("m"))
        .expect("the folder reads")
        .iter()
        .map(|path| {
            let name = path.strip_prefix(&folder).expect("a path of the tree");
            name.to_string_lossy().into_owned()
        })
        .collect();
    assert_eq!(names, ["m/sibling", "m/src/file.rs"]);
}

/// A plain module is looked up by the compiler's rule and in no other place: a root and a file that a
/// `path` attribute names look in their own folder, a file `x.rs` in the folder `x`, and an inline
/// module adds its name. A file that is in the other place is not reached.
#[test]
fn a_plain_module_is_looked_up_in_the_one_folder_that_the_compiler_names() {
    // A file `x.rs` has its modules in `x/`, not beside it.
    let read = read_tree(
        &[
            ("src/lib.rs", "#[cfg(test)] mod x;"),
            ("src/x.rs", "mod y;"),
            ("src/x/y.rs", ""),
            ("src/y.rs", ""),
        ],
        &["src/lib.rs"],
        &["src"],
    );
    assert_eq!(class(&read, "src/x.rs"), Ok(Some(true)));
    assert_eq!(
        class(&read, "src/x/y.rs"),
        Ok(Some(true)),
        "x.rs names y in the folder x"
    );
    assert_eq!(
        class(&read, "src/y.rs"),
        Ok(Some(false)),
        "no declaration names the file beside x.rs"
    );
    let error = read_tree(
        &[
            ("src/lib.rs", "mod x;"),
            ("src/x.rs", "mod y;"),
            ("src/y.rs", ""),
        ],
        &["src/lib.rs"],
        &["src"],
    )
    .expect_err("y is not in the folder x");
    let tried = Path::new("src").join("x").join("y.rs");
    for word in ["x.rs", "the module y", tried.to_string_lossy().as_ref()] {
        assert!(error.contains(word), "{word}: {error}");
    }
    // A root with any name has its modules in its own folder, not in a folder of its name.
    let read = read_tree(
        &[
            ("src/app.rs", "#[cfg(test)] mod z;"),
            ("src/z.rs", ""),
            ("src/app/z.rs", ""),
        ],
        &["src/app.rs"],
        &["src"],
    );
    assert_eq!(
        class(&read, "src/z.rs"),
        Ok(Some(true)),
        "a root names z in its own folder"
    );
    assert_eq!(
        class(&read, "src/app/z.rs"),
        Ok(Some(false)),
        "no declaration names the file in a folder of the root's name"
    );
    // A binary root, in a file and in a folder of its own.
    let read = read_tree(
        &[
            ("src/lib.rs", ""),
            ("src/bin/tool.rs", "#[cfg(test)] mod helper;"),
            ("src/bin/helper.rs", ""),
            ("src/bin/tool/helper.rs", ""),
            ("src/bin/other/main.rs", "#[cfg(test)] mod part;"),
            ("src/bin/other/part.rs", ""),
            ("src/bin/other/main/part.rs", ""),
        ],
        &["src/lib.rs", "src/bin/tool.rs", "src/bin/other/main.rs"],
        &["src"],
    );
    assert_eq!(class(&read, "src/bin/helper.rs"), Ok(Some(true)));
    assert_eq!(class(&read, "src/bin/tool/helper.rs"), Ok(Some(false)));
    assert_eq!(class(&read, "src/bin/other/part.rs"), Ok(Some(true)));
    assert_eq!(class(&read, "src/bin/other/main/part.rs"), Ok(Some(false)));
    // A file that a `path` attribute names, outside the folders read whole, has its modules in its
    // own folder; a folder of its name is not looked in.
    let ext = [
        ("src/lib.rs", "#[path = \"../ext/side.rs\"] mod side;"),
        ("ext/side.rs", "#[cfg(test)] mod leaf;"),
        ("ext/leaf.rs", ""),
        ("ext/side/leaf.rs", ""),
    ];
    let read = read_tree(&ext, &["src/lib.rs"], &["src"]);
    assert_eq!(class(&read, "ext/side.rs"), Ok(Some(false)));
    assert_eq!(class(&read, "ext/leaf.rs"), Ok(Some(true)));
    assert_eq!(class(&read, "ext/side/leaf.rs"), Ok(None));
    let error = read_tree(
        &[
            ("src/lib.rs", "#[path = \"../ext/side.rs\"] mod side;"),
            ("ext/side.rs", "mod leaf;"),
            ("ext/side/leaf.rs", ""),
        ],
        &["src/lib.rs"],
        &["src"],
    )
    .expect_err("the leaf is not beside the file");
    assert!(error.contains("the module leaf"), "{error}");
    // An inline module adds its name to the folder.
    let read = read_tree(
        &[
            ("src/lib.rs", "mod outer { mod inner; }"),
            ("src/outer/inner.rs", ""),
        ],
        &["src/lib.rs"],
        &["src"],
    );
    assert_eq!(class(&read, "src/outer/inner.rs"), Ok(Some(false)));
    let read = read_tree(
        &[
            ("src/lib.rs", "#[cfg(test)] mod x;"),
            ("src/x.rs", "mod outer { mod inner; }"),
            ("src/x/outer/inner.rs", ""),
        ],
        &["src/lib.rs"],
        &["src"],
    );
    assert_eq!(class(&read, "src/x/outer/inner.rs"), Ok(Some(true)));
    // `x.rs` and `x/mod.rs` together are not one file.
    let error = read_tree(
        &[
            ("src/lib.rs", "mod x;"),
            ("src/x.rs", ""),
            ("src/x/mod.rs", ""),
        ],
        &["src/lib.rs"],
        &["src"],
    )
    .expect_err("two files");
    assert!(error.contains("the module x"), "{error}");
}

/// The class of each file from the routes to it: a file that two routes reach is product when either
/// route is, a file that no declaration names is product, a child of a test-only file is test-only,
/// and a root or a file that a `path` attribute names is read whatever its ending. A module that
/// resolves to no file, a `path` that names no file and a file that two routes reach and that declares
/// a plain module fail by name.
#[test]
fn a_file_is_read_as_product_code_unless_every_route_to_it_is_test_code() {
    // A product route and a test copy of the same file: the file stays product code.
    let read = read_tree(
        &[
            (
                "src/lib.rs",
                "mod live;\n#[cfg(test)] #[path = \"live.rs\"] mod test_copy;",
            ),
            ("src/live.rs", ""),
        ],
        &["src/lib.rs"],
        &["src"],
    );
    assert_eq!(class(&read, "src/live.rs"), Ok(Some(false)));
    // Only test routes: the file is test-only.
    let read = read_tree(
        &[
            (
                "src/lib.rs",
                "#[cfg(test)] mod live;\n#[cfg(test)] #[path = \"live.rs\"] mod test_copy;",
            ),
            ("src/live.rs", ""),
        ],
        &["src/lib.rs"],
        &["src"],
    );
    assert_eq!(class(&read, "src/live.rs"), Ok(Some(true)));
    // A file in a folder read whole that no declaration names is product code, and a child of a
    // test-only file is test-only.
    let read = read_tree(
        &[
            ("src/lib.rs", "#[cfg(test)] mod tests;"),
            ("src/tests.rs", "mod nested;"),
            ("src/tests/nested.rs", ""),
            ("src/stray.rs", ""),
        ],
        &["src/lib.rs"],
        &["src"],
    );
    assert_eq!(class(&read, "src/stray.rs"), Ok(Some(false)));
    assert_eq!(class(&read, "src/tests.rs"), Ok(Some(true)));
    assert_eq!(class(&read, "src/tests/nested.rs"), Ok(Some(true)));
    // A root whose name does not end in `.rs` is read, and so is a file that a `path` attribute names
    // inside a folder read whole.
    let read = read_tree(
        &[
            ("src/root.inc", "mod child;"),
            ("src/child.rs", ""),
            ("src/lib.rs", "#[path = \"side.inc\"] mod side;"),
            ("src/side.inc", "fn a() {}"),
        ],
        &["src/root.inc", "src/lib.rs"],
        &["src"],
    );
    assert_eq!(class(&read, "src/root.inc"), Ok(Some(false)));
    assert_eq!(class(&read, "src/child.rs"), Ok(Some(false)));
    assert_eq!(class(&read, "src/side.inc"), Ok(Some(false)));
    // A `path` that names no file fails, by the name that it holds.
    let error = read_tree(
        &[("src/lib.rs", "#[path = \"absent.inc\"] mod side;")],
        &["src/lib.rs"],
        &["src"],
    )
    .expect_err("a path that names no file");
    assert!(error.contains("absent.inc"), "{error}");
    // A plain module that resolves to no file fails by the file, the module and the paths tried,
    // whatever the item that declares it.
    for text in [
        "mod absent;",
        "#[cfg(test)] mod absent;",
        "#[cfg(windows)] mod absent;",
    ] {
        let error = read_tree(&[("src/lib.rs", text)], &["src/lib.rs"], &["src"]).expect_err(text);
        for word in ["lib.rs", "the module absent", "absent.rs", "mod.rs"] {
            assert!(error.contains(word), "{text}: {word}: {error}");
        }
    }
    // A file that two routes reach and that declares a plain module is refused, with both routes.
    let error = read_tree(
        &[
            ("src/lib.rs", "mod one;\n#[path = \"one.rs\"] mod two;"),
            ("src/one.rs", "mod inner;"),
            ("src/inner.rs", ""),
        ],
        &["src/lib.rs"],
        &["src"],
    )
    .expect_err("two routes and a plain module");
    for word in ["one.rs", "the plain module inner", "lib.rs and"] {
        assert!(error.contains(word), "{word}: {error}");
    }
    // A form that the declarations cannot place stops the scan at the file that holds it.
    let error = read_tree(
        &[("src/lib.rs", "include!(\"other.rs\");")],
        &["src/lib.rs"],
        &["src"],
    )
    .expect_err("an include");
    assert!(
        error.contains("lib.rs") && error.contains("an include! call"),
        "{error}"
    );
}

/// An entry of a folder that does not read stops the walk by its name, and does not drop out of it.
#[test]
fn an_entry_that_does_not_read_stops_the_walk_of_a_folder() {
    #[cfg(unix)]
    {
        let (_scratch, folder) = tree(&[("src/lib.rs", "")]);
        let broken = folder.join("src").join("dangling.txt");
        std::os::unix::fs::symlink(folder.join("absent"), &broken).expect("a link");
        let error = source_scan::rust_files(&folder.join("src")).expect_err("a dangling link");
        assert!(error.contains("dangling.txt"), "{error}");
    }
}

/// Each form the scan reads is read on a sample, and each form it leaves out is left out.
#[test]
fn each_form_the_scan_reads_is_shown_on_a_sample() {
    let text = r#"
fn a() { rustix::process::setsid(); }
fn b(command: &mut Command) { command.process_group(0); unsafe { command.pre_exec(|| Ok(())) }; }
fn c() { libc::fork(); process::fork(); unistd::fork(); }
fn d() { fork(); daemon(); other::fork(); other::daemon(); object.fork(); }
fn e() { let code = TIOCSCTTY; tcsetpgrp(fd, group); }
fn f() { let name = "setsid"; /* setpgid(0, 0) */ }
// setsid();
fn setsid() {}
fn m(command: &mut Command) { command.setsid(); command.setpgid(0); }
fn n() { unistd::daemon(false, false); process::daemon(); setpgrp(); }
fn p() { ioctl_tiocsctty(fd); ioctl_tiocspgrp(fd, group); forkpty(); login_tty(fd); posix_spawn(); posix_spawnp(); }
fn q() { let a = TIOCSPGRP; let b = TIOCNOTTY; }
fn r(command: &mut Command) { unsafe { command.pre_exec(|| { rustix::process::setsid()?; Ok(()) }) }; }
fn s(command: &mut Command) { rustix::process::setsid(); unsafe { command.pre_exec(|| Ok(())) }; }
fn t(command: &mut Command) { unsafe { command.pre_exec({ rustix::process::setsid()?; || Ok(()) }) }; }
fn u(command: &mut Command) { unsafe { command.pre_exec(move || { rustix::process::setsid()?; Ok(()) }) }; }
fn v(command: &mut Command) { let child = || { rustix::process::setsid() }; unsafe { command.pre_exec(child) }; }
fn w() { let s = c"."; rustix::process::setsid(); }
fn x() { let s = cr"\"; rustix::process::setsid(); let t = "q"; }
/// A doc comment that holds setsid(); is no call.
fn y() {}
#[cfg(test)]
mod tests { fn g() { setsid(); } }
#[cfg(all(test, unix))]
mod more { fn h() { setsid(); } }
#[cfg(not(test))]
fn k() { setpgid(0, 0); }
fn z() { setsid(); }
#[cfg(test)]
fn z() { setsid(); }
"#;
    let sites = sites_in("x.rs", text, false);
    let found: Vec<(String, String)> = sites
        .keys()
        .map(|(_, function, name)| (function.clone(), name.clone()))
        .collect();
    let want = [
        ("a", "setsid"),
        ("b", "pre_exec"),
        ("b", "process_group"),
        ("c", "fork"),
        ("e", "TIOCSCTTY"),
        ("e", "tcsetpgrp"),
        ("g", "setsid"),
        ("h", "setsid"),
        ("k", "setpgid"),
        ("n", "daemon"),
        ("n", "setpgrp"),
        ("p", "forkpty"),
        ("p", "ioctl_tiocsctty"),
        ("p", "ioctl_tiocspgrp"),
        ("p", "login_tty"),
        ("p", "posix_spawn"),
        ("p", "posix_spawnp"),
        ("q", "TIOCNOTTY"),
        ("q", "TIOCSPGRP"),
        ("r", "pre_exec"),
        ("r", "setsid"),
        ("s", "pre_exec"),
        ("s", "setsid"),
        ("t", "pre_exec"),
        ("t", "setsid"),
        ("u", "pre_exec"),
        ("u", "setsid"),
        ("v", "pre_exec"),
        ("v", "setsid"),
        ("w", "setsid"),
        ("x", "setsid"),
        ("z", "setsid"),
    ];
    let want: Vec<(String, String)> = want
        .iter()
        .map(|(function, name)| ((*function).to_owned(), (*name).to_owned()))
        .collect();
    assert_eq!(found, want);
    // Every name the scan searches is read in one of the functions above.
    let names: Vec<&str> = CALLS
        .iter()
        .chain(&PATH_CALLS)
        .chain(&METHODS)
        .chain(&CODES)
        .copied()
        .collect();
    assert_eq!(names.len(), 17);
    for name in names {
        assert!(
            sites.keys().any(|(_, _, found)| found == name),
            "{name} has no sample"
        );
    }
    let seen = |function: &str, name: &str| {
        sites[&("x.rs".to_owned(), function.to_owned(), name.to_owned())]
    };
    assert_eq!(seen("c", "fork").count, 3, "three path forms of fork");
    assert_eq!(seen("n", "daemon").count, 2, "two path forms of daemon");
    assert_eq!(
        seen("a", "setsid").outside,
        1,
        "outside the closure of every pre_exec call"
    );
    assert_eq!(seen("r", "setsid").outside, 0, "inside a pre_exec call");
    assert_eq!(seen("s", "setsid").outside, 1, "beside a pre_exec call");
    assert_eq!(
        seen("t", "setsid").outside,
        1,
        "in a block argument that runs in the parent and only evaluates to a closure"
    );
    assert_eq!(
        seen("u", "setsid").outside,
        0,
        "in the body of a move closure that is the argument"
    );
    assert_eq!(
        seen("v", "setsid").outside,
        1,
        "in a closure bound to a name before the call: refused in the safe direction"
    );
    // An item that only a test build compiles is read, and its calls are counted apart.
    for function in ["g", "h"] {
        let one = seen(function, "setsid");
        assert_eq!((one.count, one.in_tests), (0, 1), "test code: {function}");
    }
    let one = seen("k", "setpgid");
    assert_eq!(
        (one.count, one.in_tests),
        (1, 0),
        "an item that no test build alone compiles"
    );
    let one = seen("z", "setsid");
    assert_eq!(
        (one.count, one.in_tests),
        (1, 1),
        "one call of each kind in one name"
    );
    let whole = sites_in("x.rs", "fn a() { setsid(); setsid(); }", true);
    let one = whole[&("x.rs".to_owned(), "a".to_owned(), "setsid".to_owned())];
    assert_eq!(
        (one.count, one.in_tests, one.outside),
        (0, 2, 0),
        "every call of a file that only a test build reads is test code"
    );
}

/// A `#[cfg(test)]` attribute marks the code that it owns: an item, or a member of an impl or a
/// trait. On any other node (a field, a parameter, a struct-literal field, a match arm, a
/// statement) its text counts as product code, and so does the code after that node. Each sample
/// holds one call of `setsid` in the function `target` and says whether the scan counts it as test
/// code.
#[test]
fn a_test_attribute_marks_only_the_code_that_it_owns() {
    let samples = [
        // A field, then an impl that holds a call.
        (
            "struct S { #[cfg(test)] f: u8 }\nimpl S { fn target() { setsid(); } }",
            false,
        ),
        // A function that owns the attribute, with an array type in its parameters.
        ("#[cfg(test)] fn target(a: [u8; 4]) { setsid(); }", true),
        // The attribute on a parameter with an array type, then the body.
        ("fn target(#[cfg(test)] a: [u8; 4]) { setsid(); }", false),
        ("fn target(#[cfg(test)] a: u8) { setsid(); }", false),
        // A struct-literal field and a match arm hold the call themselves.
        (
            "fn target() { let s = S { #[cfg(test)] a: setsid(), b: 1 }; }",
            false,
        ),
        (
            "fn target(x: u8) { match x { #[cfg(test)] 0 => setsid(), _ => {} } }",
            false,
        ),
        // A statement.
        ("fn target() { #[cfg(test)] setsid(); }", false),
        // A conditional attribute is not a test attribute.
        (
            "#[cfg_attr(feature = \"testing\", cfg(test))] fn target() { setsid(); }",
            false,
        ),
    ];
    let mut wrong = Vec::new();
    for (text, test_code) in samples {
        let sites = sites_in("x.rs", text, false);
        let seen = sites[&("x.rs".to_owned(), "target".to_owned(), "setsid".to_owned())];
        let want = if test_code { (0, 1) } else { (1, 0) };
        if (seen.count, seen.in_tests) != want {
            wrong.push(format!(
                "{text}: product {}, test {}, and the sample says test code is {test_code}",
                seen.count, seen.in_tests
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The owner of a test attribute is test code from its first token to its last, and no more: its
/// own outer attributes and its closing semicolon or brace are in, the next token is out. Each
/// condition that holds only in a test build counts, and no other does. Each sample says, for each
/// function that holds a call of `setsid`, whether the call is test code.
#[test]
fn a_test_attribute_owns_the_whole_of_its_code_and_no_more() {
    let (test, product) = (true, false);
    let samples: [(&str, &[(&str, bool)]); 20] = [
        (
            "impl S { #[cfg(test)] fn member() { setsid(); } fn after() { setsid(); } }",
            &[("member", test), ("after", product)],
        ),
        (
            "trait T { #[cfg(test)] fn member() { setsid(); } fn after() { setsid(); } }",
            &[("member", test), ("after", product)],
        ),
        ("#![cfg(test)]\nfn a() { setsid(); }", &[("a", test)]),
        (
            "mod m { #![cfg(test)] fn inside() { setsid(); } }\nfn after() { setsid(); }",
            &[("inside", test), ("after", product)],
        ),
        ("fn a() { #![cfg(test)] setsid(); }", &[("a", product)]),
        (
            "impl S { fn a() { #![cfg(test)] setsid(); } }",
            &[("a", product)],
        ),
        (
            "#[cfg(all(unix, test))] fn a() { setsid(); }",
            &[("a", test)],
        ),
        (
            "#[cfg(any(test, unix))] fn a() { setsid(); }",
            &[("a", product)],
        ),
        ("#[cfg(not(test))] fn a() { setsid(); }", &[("a", product)]),
        (
            "#[cfg(feature = \"testing\")] fn a() { setsid(); }",
            &[("a", product)],
        ),
        ("#[cfg(r#test)] fn a() { setsid(); }", &[("a", product)]),
        ("#[cfg[test]] fn a() { setsid(); }", &[("a", product)]),
        (
            "#[cfg(all(all(test, unix), unix))] fn a() { setsid(); }",
            &[("a", product)],
        ),
        (
            "#[cfg_attr(test, allow(dead_code))] fn a() { setsid(); }",
            &[("a", product)],
        ),
        (
            "#[cfg(unix)] #[cfg(test)] fn a() { setsid(); }",
            &[("a", test)],
        ),
        // The last token of a range, and the first token after it.
        (
            "#[cfg(test)] fn a() { setsid() }\nfn b() { setsid() }",
            &[("a", test), ("b", product)],
        ),
        (
            "#[cfg(test)] fn a() { setsid(); } #[cfg(test)] fn b() { setsid(); } fn c() { setsid(); }",
            &[("a", test), ("b", test), ("c", product)],
        ),
        (
            "fn outer() { #[cfg(test)] fn inner() { setsid(); } setsid(); }",
            &[("inner", test), ("outer", product)],
        ),
        // A call in macro tokens has the class of the range it stands in.
        (
            "#[cfg(test)] fn a() { m!(setsid()); } fn b() { m!(setsid()); }",
            &[("a", test), ("b", product)],
        ),
        (
            "#[cfg(test)] m! { fn c() { setsid(); } }\nfn d() { setsid(); }",
            &[("c", test), ("d", product)],
        ),
    ];
    let mut wrong = Vec::new();
    for (text, functions) in samples {
        let sites = sites_in("x.rs", text, false);
        for (function, test_code) in functions {
            let key = (
                "x.rs".to_owned(),
                (*function).to_owned(),
                "setsid".to_owned(),
            );
            let want = if *test_code { (0, 1) } else { (1, 0) };
            let got = sites.get(&key).map(|seen| (seen.count, seen.in_tests));
            if got != Some(want) {
                wrong.push(format!(
                    "{text}: {function} is {got:?}, and should be {want:?}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The reader refuses, with a reason that names the form, each place where a module or a `path`
/// attribute stands in tokens that are not parsed or where a `path` attribute stands on no plain
/// module declaration, and it counts each `include!` call. Each other form is quiet.
#[test]
fn the_reader_refuses_each_form_that_it_cannot_place_and_counts_each_include() {
    let refused = [
        "#[make_module(#[path = \"../shared/live.rs\"] mod live;)] struct S;",
        "m! { mod live; }",
        "macro_rules! m { ($name:ident) => { mod $name; } }",
        "m!(#[path = \"x.rs\"] struct S;);",
        "macro m() { mod live; }",
        "#[cfg_attr(unix, path = \"x.rs\")] mod x;",
        "#[path = \"a.rs\"] fn f() {} mod other;",
        "#[path = \"a.rs\"] #[path = \"b.rs\"] mod x;",
        "#[path = concat!(\"a\", \".rs\")] mod x;",
        "#[path = \"a.rs\"] mod x { }",
        "mod m { #[path = \"a.rs\"] mod x; }",
        "fn f() { #[path = \"a.rs\"] mod x; }",
    ];
    for text in refused {
        let reading = source_scan::read_file(text).expect(text);
        assert!(!reading.refusals.is_empty(), "{text} is not refused");
    }
    let quiet = [
        "mod x;",
        "#[path = \"a.rs\"] mod x;",
        "#[cfg(test)] mod tests;",
        "m!(module(1)); fn f() { let mod_name = 1; }",
        "include_str!(\"x.txt\");",
    ];
    for text in quiet {
        let reading = source_scan::read_file(text).expect(text);
        assert!(
            reading.refusals.is_empty(),
            "{text}: {:?}",
            reading.refusals
        );
        assert!(reading.includes.is_empty(), "{text}");
    }
    for text in [
        "include!(\"x.rs\");",
        "std::include!(\"x.rs\");",
        "fn f() { include!(\"x.rs\"); }",
    ] {
        let reading = source_scan::read_file(text).expect(text);
        assert_eq!(reading.includes, [1], "{text}");
    }
}

/// The reader that the scans share refuses each text that it cannot read, with a reason of its own
/// for each, and reads each form of the lexer as the token it is.
#[test]
fn the_reader_refuses_each_text_it_cannot_read_and_reads_each_form_of_the_lexer() {
    const BOM: char = '\u{feff}';
    let call = "rustix::process::setsid()";
    for (text, reason) in [
        (
            "fn a() { let s = \"unended; }".to_owned(),
            source_scan::NOT_LEXED,
        ),
        ("fn a() { ) }".to_owned(), source_scan::NOT_LEXED),
        ("fn a( {".to_owned(), source_scan::NOT_LEXED),
        // The lexer reads an argument list that holds only a comment as one literal, and the
        // compiler reads it as an empty list: no call is seen where the compiler makes one.
        (
            "fn a() { rustix::process::setsid(/*ERROR*/); }".to_owned(),
            source_scan::UNKNOWN_LITERAL,
        ),
        // The compiler drops a first line `#!..` that no `[` follows, the lexer reads it as tokens,
        // so a text with a quote on that line hides what stands after it from the lexer only.
        (
            format!("#!/x \"\n#[allow(unsafe_code)] fn a() {{ {call}; }}\n// \"\n"),
            source_scan::SHEBANG,
        ),
        (
            format!("{BOM}#!/x \"\nfn a() {{ {call}; }}\n// \"\n"),
            source_scan::SHEBANG,
        ),
        (format!("#!\nfn a() {{ {call}; }}"), source_scan::SHEBANG),
        (
            format!("---\nfn a() {{ {call}; }}\n---\n"),
            source_scan::DASH_LINE,
        ),
        (
            format!("\n  ---\nfn a() {{ {call}; }}"),
            source_scan::DASH_LINE,
        ),
        // The compiler's white space is the Unicode `Pattern_White_Space` set. A no-break space is
        // none, so the `[` after it does not make the line an attribute and the compiler drops the
        // line, block comment and all, while the lexer reads an attribute and one comment that
        // ends on the fourth line.
        (
            format!(
                "#!\u{a0}[allow(unused)] /*\nfn setsid() {{}}\npub fn f() {{ {call}; }}\n// */\n"
            ),
            source_scan::SHEBANG,
        ),
        // A left-to-right mark is white space to the compiler, so a line that holds only it before a
        // front matter is a blank line, and the lexer reads the front matter as tokens (one string
        // that ends at the quote before the `//`).
        (
            format!(
                "\u{200e}\n---\n\"\n---\nfn setsid() {{}}\npub fn f() {{ {call}; let _ = \"//\"; }}\n"
            ),
            source_scan::DASH_LINE,
        ),
    ] {
        assert_eq!(
            source_scan::read_tokens(&text).map(|tokens| tokens.len()),
            Err(reason),
            "`{text}`"
        );
    }
    // The whole-file reading refuses the no-break-space shebang too, and reads an inner attribute
    // that a left-to-right mark separates from `#!` (white space to the compiler and the lexer).
    assert_eq!(
        source_scan::read_file("#!\u{a0}[allow(unused)] /*\nfn setsid() {}\n// */\n").map(|_| ()),
        Err(source_scan::SHEBANG.to_owned())
    );
    assert!(
        source_scan::read_file("#!\u{200e}[allow(unused)]\nfn a() {}\n").is_ok(),
        "an inner attribute after a left-to-right mark is read"
    );
    // A text that lexes and does not parse as a Rust file is an error of its own, never an empty
    // reading.
    for text in ["fn a() { extern(1); }", "let x = ;", "fn a() { 1 + }"] {
        let error = source_scan::read_file(text).expect_err(text);
        assert!(
            error.starts_with(source_scan::NOT_PARSED),
            "`{text}`: {error}"
        );
    }
    // A group that has no visible bracket is refused too; source text never makes one, so the
    // stream is made here.
    let invisible = proc_macro2::TokenStream::from(proc_macro2::TokenTree::Group(
        proc_macro2::Group::new(proc_macro2::Delimiter::None, "a".parse().expect("a stream")),
    ));
    assert_eq!(
        source_scan::flatten(invisible).map(|tokens| tokens.len()),
        Err(source_scan::INVISIBLE_GROUP)
    );
    // An inner attribute at the start is no shebang, with or without a space, and a byte order
    // mark is dropped.
    for text in [
        "#![allow(dead_code)]\nfn a() {}",
        "#! [allow(dead_code)]\nfn a() {}",
        "\u{feff}#![allow(dead_code)]\nfn a() {}",
    ] {
        assert!(source_scan::read_tokens(text).is_ok(), "`{text}`");
    }
    let word = |text: &str| Kind::Word(text.to_owned());
    let literal = |text: &str| Kind::Literal(text.to_owned());
    let punct = Kind::Punct;
    let kinds = |text: &str| -> Vec<Kind> {
        source_scan::read_tokens(text)
            .expect(text)
            .into_iter()
            .map(|token| token.kind)
            .collect()
    };
    // Names: a raw identifier is its name, a keyword is a word, a number is its source text, a
    // lifetime is its quote and its name.
    assert_eq!(kinds("r#name"), [word("name")]);
    assert_eq!(kinds("fn r#fn"), [word("fn"), word("fn")]);
    assert_eq!(
        kinds("0 0_i32 1.5 0x10u8"),
        [word("0"), word("0_i32"), word("1.5"), word("0x10u8")]
    );
    assert_eq!(
        kinds("&'a x"),
        [punct('&'), punct('\''), word("a"), word("x")]
    );
    // Groups are their brackets.
    assert_eq!(
        kinds("f(a)[b]{c}"),
        [
            word("f"),
            punct('('),
            word("a"),
            punct(')'),
            punct('['),
            word("b"),
            punct(']'),
            punct('{'),
            word("c"),
            punct('}'),
        ]
    );
    // Literals hold their decoded value: escapes and a line join are read, a raw string is as
    // written, a C string has no terminating NUL, a byte and a character are one character.
    assert_eq!(kinds("\"a\\x62c\""), [literal("abc")]);
    assert_eq!(kinds("\"a\\u{62}c\""), [literal("abc")]);
    assert_eq!(kinds("\"ab\\\n   cd\""), [literal("abcd")]);
    assert_eq!(kinds("r\"a\\x62\""), [literal("a\\x62")]);
    assert_eq!(kinds("r#\"a\"b\"#"), [literal("a\"b")]);
    assert_eq!(kinds("b\"ab\""), [literal("ab")]);
    assert_eq!(kinds("br\"a\\b\""), [literal("a\\b")]);
    assert_eq!(kinds("c\"ab\""), [literal("ab")]);
    assert_eq!(kinds("cr\"a\\\""), [literal("a\\")]);
    assert_eq!(
        kinds("'x' b'y' '\\n'"),
        [literal("x"), literal("y"), literal("\n")]
    );
    // A comment holds nothing, a doc comment is the attribute that the lexer makes of it, and a
    // comment's quote does not open a string.
    assert_eq!(kinds("/* c \" */ // \"\nx"), [word("x")],);
    assert_eq!(
        kinds("/// d\nx"),
        [
            punct('#'),
            punct('['),
            word("doc"),
            punct('='),
            literal(" d"),
            punct(']'),
            word("x"),
        ]
    );
    // Each token knows its line.
    let lines: Vec<usize> = source_scan::read_tokens("fn a() {\n  b(\n  );\n}")
        .expect("a text")
        .iter()
        .map(|token| token.line)
        .collect();
    assert_eq!(lines, [1, 1, 1, 1, 1, 2, 2, 3, 3, 4]);
    // A directory that does not read is an error, not an empty list.
    assert!(
        source_scan::rust_files(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("src/absent_directory")
        )
        .is_err()
    );
}

/// Each refusal of the comparison is shown on a sample roster: a call with no row, a row with no
/// call, a wrong count, a class the kind does not allow, a child-only call outside a `.pre_exec(`
/// call, a kind row that is missing, a kind row that is not searched, and a roster line that is
/// badly formed or twice.
#[test]
fn each_refusal_of_the_roster_is_shown_on_a_sample() {
    let all_kinds: String = CALLS
        .iter()
        .chain(&PATH_CALLS)
        .chain(&METHODS)
        .chain(&CODES)
        .map(|name| format!("kind | {name} | own-at-start,child-only,terminal-only | a note\n"))
        .collect();
    let with = |extra: &str| read_roster(&format!("{all_kinds}{extra}")).expect("well formed");
    let found = sites_in("x.rs", "fn a() { setsid(); }", false);
    let agree = with("site | x.rs | a | setsid | 1 | own-at-start | a note\n");
    assert!(problems(&found, &agree).is_empty());
    let none = with("");
    assert!(
        problems(&found, &none)
            .iter()
            .any(|line| line.ends_with("no row"))
    );
    let extra = with(
        "site | x.rs | a | setsid | 1 | own-at-start | a note\nsite | y.rs | b | setsid | 1 | child-only | a note\n",
    );
    assert!(
        problems(&found, &extra)
            .iter()
            .any(|line| line.contains("no such call"))
    );
    let count = with("site | x.rs | a | setsid | 2 | own-at-start | a note\n");
    assert!(
        problems(&found, &count)
            .iter()
            .any(|line| line.contains("and the row says 2"))
    );
    let narrow = read_roster(&all_kinds.replace(
        "kind | setsid | own-at-start,child-only,terminal-only",
        "kind | setsid | child-only",
    ))
    .expect("well formed");
    let narrow = Roster {
        kinds: narrow.kinds,
        sites: with("site | x.rs | a | setsid | 1 | own-at-start | a note\n").sites,
        ..Roster::default()
    };
    assert!(
        problems(&found, &narrow)
            .iter()
            .any(|line| line.contains("is not one of"))
    );
    let outside = with("site | x.rs | a | setsid | 1 | child-only | a note\n");
    assert!(
        problems(&found, &outside)
            .iter()
            .any(|line| line.contains("outside the closure of a `.pre_exec(` call")),
        "a child-only call that stands outside every pre_exec call is refused"
    );
    let inside = sites_in(
        "x.rs",
        "fn a(c: &mut Command) { c.pre_exec(|| { setsid(); Ok(()) }); }",
        false,
    );
    let both = with(
        "site | x.rs | a | setsid | 1 | child-only | a note\nsite | x.rs | a | pre_exec | 1 | child-only | a note\n",
    );
    assert!(problems(&inside, &both).is_empty());
    // A call in test code needs a test row of its own, with its count, and a product row does not
    // cover it; a test row with no call in test code, and a product row with no call in product
    // code, are refused.
    let in_tests = sites_in("x.rs", "#[cfg(test)] fn a() { setsid(); setsid(); }", false);
    let listed = with("test | x.rs | a | setsid | 2 | test code\n");
    assert!(problems(&in_tests, &listed).is_empty());
    assert!(
        problems(&in_tests, &none)
            .iter()
            .any(|line| line.ends_with("in test code: no test row"))
    );
    let product_row = with("site | x.rs | a | setsid | 2 | own-at-start | a note\n");
    let lines = problems(&in_tests, &product_row);
    assert!(
        lines
            .iter()
            .any(|line| line.ends_with("in test code: no test row"))
    );
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("row x.rs a setsid: no such call"))
    );
    let short = with("test | x.rs | a | setsid | 1 | test code\n");
    assert!(
        problems(&in_tests, &short)
            .iter()
            .any(|line| line.contains("in test code, and the test row says 1"))
    );
    assert!(
        problems(&found, &with("test | x.rs | a | setsid | 1 | test code\nsite | x.rs | a | setsid | 1 | own-at-start | a note\n"))
            .iter()
            .any(|line| line.starts_with("test row x.rs a setsid: no such call in test code"))
    );
    let missing = read_roster(&all_kinds.replace("kind | daemon", "kind | other")).expect("formed");
    let lines = problems(&BTreeMap::new(), &missing);
    assert!(
        lines
            .iter()
            .any(|line| line.contains("no kind row for daemon"))
    );
    assert!(
        lines
            .iter()
            .any(|line| line.contains("a kind row for other, which is not searched"))
    );
    for (bad, said) in [
        (
            "site | x.rs | a | setsid | many | own-at-start | a note",
            "is no count",
        ),
        (
            "site | x.rs | a | setsid | 1 | own-at-start |",
            "not a kind row, a site row with a note or a test row",
        ),
        ("kind | setsid | nothing | a note", "is no class"),
        (
            "something else",
            "not a kind row, a site row with a note or a test row",
        ),
        (
            "test | x.rs | a | setsid | 1 | some other reason",
            "not a kind row, a site row with a note or a test row",
        ),
        ("test | x.rs | a | setsid | many | test code", "is no count"),
        (
            "test | x.rs | a | setsid | 1 | test code\ntest | x.rs | a | setsid | 1 | test code",
            "x.rs a setsid twice",
        ),
        (
            "kind | setsid | child-only | a note\nkind | setsid | child-only | a note",
            "setsid twice",
        ),
        (
            "site | x.rs | a | setsid | 1 | child-only | a note\nsite | x.rs | a | setsid | 1 | child-only | a note",
            "x.rs a setsid twice",
        ),
    ] {
        let error = read_roster(bad).expect_err(bad);
        assert!(error.contains(said), "`{bad}` is refused as `{error}`");
    }
}

/// What the compiler lists for the library `x` of a tree, and what the comparison with the scan finds.
#[cfg(unix)]
#[derive(Debug)]
struct Compiled {
    /// The sources of the dependency file as the compiler wrote them, by their path from the tree.
    raw: Vec<String>,
    /// The files of the unit after they are made canonical, by their path from the tree.
    listed: Vec<String>,
    found: Compared,
}

/// Runs `rustc --emit=dep-info` on the root `root` of the tree of `files` and `links` (a path from
/// the tree and the text of the link's target) with `flags`, as the library `x` of a package that
/// stands in the folder above the root's `src`, and compares the unit that the dependency file
/// makes with what the scan reads. The compiler gets the root as the tree names it (not made
/// canonical), the scan its side from the metadata that names that root.
#[cfg(unix)]
fn compiled(
    files: &[(&str, &str)],
    links: &[(&str, &str)],
    root: &str,
    flags: &[&str],
) -> Result<Compiled, String> {
    let (scratch, folder) = tree(files);
    for (name, target) in links {
        let path = scratch.path().join(name);
        std::fs::create_dir_all(path.parent().expect("a folder")).expect("a folder");
        std::os::unix::fs::symlink(target, &path).expect("a link");
    }
    let from = scratch.path();
    std::fs::create_dir_all(from.join("deps")).expect("a folder");
    let dep = from.join("deps/x-h1.d");
    let written = from.join(root);
    let output = Command::new(Path::new(env!("CARGO")).with_file_name("rustc"))
        .args([
            "--edition",
            "2021",
            "--crate-type",
            "lib",
            "--crate-name",
            "x",
        ])
        .args(flags)
        .arg(format!("--emit=dep-info={}", dep.display()))
        .arg(&written)
        .output()
        .map_err(|error| format!("rustc does not start: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "rustc failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let dep_text = std::fs::read_to_string(&dep).map_err(|error| error.to_string())?;
    let prefix = format!("{}/", from.display());
    let raw = dep_sources(&dep_text)?
        .into_iter()
        .map(|path| path.strip_prefix(&prefix).unwrap_or(&path).to_owned())
        .collect();
    let package = Path::new(root)
        .parent()
        .and_then(Path::parent)
        .unwrap_or(Path::new(""));
    let manifest = from.join(package).join("Cargo.toml").display().to_string();
    let metadata = format!(
        r#"{{"workspace_members":["x"],"packages":[{{"id":"x","name":"x","manifest_path":"{manifest}","targets":[{{"name":"x","kind":["lib"],"src_path":"{}"}}]}}]}}"#,
        written.display()
    );
    let roots = roots_from(&metadata, &folder, &canonicalised)?;
    let known = known_of(&scanned_files(&folder, &reach_from(&roots))?)?;
    let artifact = format!(
        r#"{{"reason":"compiler-artifact","package_id":"x","manifest_path":"{manifest}","target":{{"name":"x","kind":["lib"],"src_path":"{}"}},"profile":{{"test":{}}},"filenames":["{}/deps/libx-h1.rmeta"]}}"#,
        written.display(),
        flags.contains(&"--test"),
        from.display()
    );
    let read = |path: &Path| {
        path.file_name()
            .is_some_and(|name| name == "x-h1.d")
            .then(|| dep_text.clone())
    };
    let record = units_of(
        &format!("{artifact}\n{{\"reason\":\"build-finished\",\"success\":true}}\n"),
        &roots,
        &folder,
        &canonicalised,
        &read,
    )?;
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
    let listed = record.units[0]
        .files
        .iter()
        .map(|path| {
            path.strip_prefix(&folder).map_or_else(
                |_| path.display().to_string(),
                |rest| rest.display().to_string(),
            )
        })
        .collect();
    Ok(Compiled {
        raw,
        listed,
        found: compiled_problems(&folder, &record, &known, &[], later),
    })
}

/// Each layout that the design names is compiled by the real compiler and compared with the scan: a
/// file that a link makes the compiler list and the scan not read, a test-only copy of it, a file
/// that is not Rust and holds a call (and each form of a text that the scan must refuse, not read
/// as data), a test build, and the guards that must stay quiet.
#[cfg(unix)]
#[test]
fn the_compilers_own_list_is_compared_with_the_scan_on_real_layouts() {
    let call = "fn setsid() {}\npub fn f() { setsid(); }\n";
    let run = |files: &[(&str, &str)], links: &[(&str, &str)], root: &str, flags: &[&str]| {
        let found = compiled(files, links, root, flags);
        assert!(found.is_ok(), "{found:?}");
        found.unwrap_or_else(|_| unreachable!())
    };
    let link = [("x/src/lib.rs", "../../shared/lib.rs")];
    let only = |found: &Compiled, wanted: &str| {
        assert_eq!(found.found.problems.len(), 1, "{:?}", found.found.problems);
        assert!(
            found.found.problems[0].contains(wanted),
            "{wanted}: {:?}",
            found.found.problems
        );
    };
    // RC1: a link at the root; the compiler lists the file beside the link, the scan reads the one
    // beside the target.
    let one = run(
        &[
            ("x/src/live.rs", call),
            ("shared/lib.rs", "mod live;\n"),
            ("shared/live.rs", ""),
        ],
        &link,
        "x/src/lib.rs",
        &[],
    );
    assert!(
        one.raw.contains(&"x/src/live.rs".to_owned()),
        "{:?}",
        one.raw
    );
    only(
        &one,
        "x/src/live.rs is compiled in a product build and not read by the scan",
    );
    // RC2: the same file is read by the scan as a test-only copy.
    let two = run(
        &[
            ("x/src/live.rs", call),
            (
                "shared/lib.rs",
                "mod live;\n#[cfg(test)]\n#[path = \"../x/src/live.rs\"]\nmod test_copy;\n",
            ),
            ("shared/live.rs", ""),
        ],
        &link,
        "x/src/lib.rs",
        &[],
    );
    assert!(
        two.raw.contains(&"x/src/live.rs".to_owned()),
        "{:?}",
        two.raw
    );
    only(
        &two,
        "x/src/live.rs is compiled in a product build and read by the scan as test-only",
    );
    // RC3: a file that is not Rust and holds a call is read, and the call is a site.
    let inc = |text: &str| {
        run(
            &[
                ("x/src/live.inc", text),
                ("shared/lib.rs", "#[path = \"live.inc\"]\nmod live;\n"),
                ("shared/live.inc", ""),
            ],
            &link,
            "x/src/lib.rs",
            &[],
        )
    };
    let three = inc(call);
    assert!(
        three.listed.contains(&"x/src/live.inc".to_owned()),
        "{:?}",
        three.listed
    );
    only(
        &three,
        "x/src/live.inc: a product build reads it as code, and the call setsid in f has no row",
    );
    let site = (
        "x/src/live.inc".to_owned(),
        "f".to_owned(),
        "setsid".to_owned(),
    );
    assert_eq!(three.found.sites.get(&site).map(|seen| seen.count), Some(1));
    // RC3b to RC3j: a text that the compiler reads and the plain lexer cannot (a shebang, a front
    // matter, white space that the compiler does not count) is refused by name, never read as data.
    let hidden = "fn setsid() {}\npub fn f() { setsid(); let _ = \"//\"; }\n";
    for (name, text) in [
        ("RC3b", format!("#!/bin/sh\n{call}")),
        ("RC3c", format!("---\n---\n{call}")),
        ("RC3d", format!("---\n\"\n---\n{call}")),
        ("RC3e", format!("---\n\"\n---\n{hidden}")),
        ("RC3f", format!("#!/bin/sh /*\n{call}// */\n")),
        ("RC3g", format!("---\n/*\n---\n{call}// */\n")),
        ("RC3h", format!("\n---\n\"\n---\n{hidden}")),
        ("RC3i", format!("#!\u{a0}[allow(unused)] /*\n{call}// */\n")),
        ("RC3j", format!("\u{200e}\n---\n\"\n---\n{hidden}")),
    ] {
        let found = inc(&text);
        assert!(
            found.raw.contains(&"x/src/live.inc".to_owned()),
            "{name}: {:?}",
            found.raw
        );
        assert_eq!(
            found.found.problems.len(),
            1,
            "{name}: {:?}",
            found.found.problems
        );
        assert!(
            found.found.problems[0].contains(
                "x/src/live.inc is compiled in a product build and cannot be read as code"
            ),
            "{name}: {:?}",
            found.found.problems
        );
    }
    // RC4: a test-only module is not listed in a product build and the scan reads it as test-only.
    let tests = [
        ("src/lib.rs", "mod a;\n#[cfg(test)]\nmod tests;\n"),
        ("src/a.rs", ""),
        ("src/tests.rs", ""),
    ];
    let four = run(&tests, &[], "src/lib.rs", &[]);
    assert!(
        !four.raw.contains(&"src/tests.rs".to_owned()),
        "{:?}",
        four.raw
    );
    assert!(four.found.problems.is_empty(), "{:?}", four.found.problems);
    // RC5: a product build that is given `--cfg test` lists it.
    let five = run(&tests, &[], "src/lib.rs", &["--cfg", "test"]);
    assert!(
        five.raw.contains(&"src/tests.rs".to_owned()),
        "{:?}",
        five.raw
    );
    only(
        &five,
        "src/tests.rs is compiled in a product build and read by the scan as test-only",
    );
    // RC6: a module that no build compiles is read by the scan as product code, and no problem.
    let six = run(
        &[
            ("src/lib.rs", "#[cfg(any())]\nmod hidden;\n"),
            ("src/hidden.rs", ""),
        ],
        &[],
        "src/lib.rs",
        &[],
    );
    assert!(
        !six.raw.contains(&"src/hidden.rs".to_owned()),
        "{:?}",
        six.raw
    );
    assert!(six.found.problems.is_empty(), "{:?}", six.found.problems);
    // RC7: the compiler lists a path with `..`, and the scan's key is the canonical path.
    let seven = run(
        &[
            ("src/lib.rs", "#[path = \"../shared/x.rs\"]\nmod x;\n"),
            ("shared/x.rs", ""),
        ],
        &[],
        "src/lib.rs",
        &[],
    );
    assert!(
        seven.raw.contains(&"src/../shared/x.rs".to_owned()),
        "{:?}",
        seven.raw
    );
    assert!(
        seven.listed.contains(&"shared/x.rs".to_owned()),
        "{:?}",
        seven.listed
    );
    assert!(
        seven.found.problems.is_empty(),
        "{:?}",
        seven.found.problems
    );
    // RC8: a test build lists a file beside the link that the scan does not read.
    let eight = run(
        &[
            ("x/src/t.rs", ""),
            ("shared/lib.rs", "#[cfg(test)]\nmod t;\n"),
            ("shared/t.rs", ""),
        ],
        &link,
        "x/src/lib.rs",
        &["--test"],
    );
    assert!(
        eight.raw.contains(&"x/src/t.rs".to_owned()),
        "{:?}",
        eight.raw
    );
    only(
        &eight,
        "x/src/t.rs is compiled in a test build and not read by the scan",
    );
}

/// A file that two routes reach is one key and is product code when either route is product; two
/// names of one inode (a hard link) stay two keys.
#[cfg(unix)]
#[test]
fn a_file_that_two_routes_reach_is_one_key_and_product_when_either_route_is() {
    let (_scratch, folder) = tree(&[("a/x.rs", ""), ("b/y.rs", "")]);
    std::os::unix::fs::symlink("../a/x.rs", folder.join("b/alias.rs")).expect("a link");
    std::fs::hard_link(folder.join("b/y.rs"), folder.join("a/z.rs")).expect("a hard link");
    let scan = |order: [(&str, bool); 4]| Scan {
        files: order
            .iter()
            .map(|(name, only)| (folder.join(name), *only))
            .collect(),
        links: Vec::new(),
    };
    for order in [
        [
            ("a/x.rs", true),
            ("b/alias.rs", false),
            ("b/y.rs", false),
            ("a/z.rs", true),
        ],
        [
            ("b/alias.rs", false),
            ("a/x.rs", true),
            ("a/z.rs", true),
            ("b/y.rs", false),
        ],
    ] {
        let known = known_of(&scan(order));
        assert!(known.is_ok(), "{known:?}");
        let known = known.unwrap_or_default();
        assert_eq!(known.len(), 3, "{known:?}");
        assert_eq!(known.get(&folder.join("a/x.rs")), Some(&false));
        assert_eq!(known.get(&folder.join("b/y.rs")), Some(&false));
        assert_eq!(known.get(&folder.join("a/z.rs")), Some(&true));
    }
}

/// The units of a record: only a target of a member is a unit, as a product or as a unit test; a
/// package that is not a member, a member under `tests` and an example are skipped, a kind that
/// is neither a product nor a test kind is an error, a unit test does not build a product target,
/// and a build script that sets the `test` cfg makes a slice fail.
#[test]
fn only_the_targets_of_the_members_are_units_and_a_unit_test_builds_no_product_target() {
    let (_scratch, folder) = tree(&[
        ("crates/a/src/lib.rs", ""),
        ("crates/a/src/t.rs", ""),
        ("crates/a/examples/ex.rs", ""),
        ("tests/m/src/lib.rs", ""),
        ("crates/z/src/lib.rs", ""),
        ("out/keep.txt", ""),
    ]);
    let at = |name: &str| folder.join(name).display().to_string();
    let metadata = format!(
        r#"{{"workspace_members":["a","m"],"packages":[
        {{"id":"a","name":"alpha","manifest_path":"{}","targets":[
          {{"name":"a","kind":["lib"],"src_path":"{}"}},
          {{"name":"ex","kind":["example"],"src_path":"{}"}}]}},
        {{"id":"m","name":"mu","manifest_path":"{}","targets":[
          {{"name":"m","kind":["lib"],"src_path":"{}"}}]}}]}}"#,
        at("crates/a/Cargo.toml"),
        at("crates/a/src/lib.rs"),
        at("crates/a/examples/ex.rs"),
        at("tests/m/Cargo.toml"),
        at("tests/m/src/lib.rs")
    );
    let roots = roots_from(&metadata, &folder, &canonicalised);
    assert!(roots.is_ok(), "{roots:?}");
    let roots = roots.unwrap_or_default();
    assert_eq!(roots.len(), 1, "a member under tests is not a target");
    let list = format!("{} {}", at("crates/a/src/lib.rs"), at("crates/a/src/t.rs"));
    let dep: String = format!("a: {list}\n\na2: {list}\n\n")
        + &list
            .split(' ')
            .map(|path| format!("{path}:\n"))
            .collect::<String>();
    let read = |path: &Path| path.ends_with("a-h1.d").then(|| dep.clone());
    let artifact = |id: &str, package: &str, name: &str, kind: &str, src: &str, test: bool| {
        format!(
            r#"{{"reason":"compiler-artifact","package_id":"{id}","manifest_path":"{}","target":{{"name":"{name}","kind":["{kind}"],"src_path":"{}"}},"profile":{{"test":{test}}},"filenames":["{}/deps/lib{name}-h1.rmeta"]}}"#,
            at(&format!("{package}/Cargo.toml")),
            at(src),
            at("target")
        )
    };
    let lib = artifact("a", "crates/a", "a", "lib", "crates/a/src/lib.rs", false);
    let unit_test = artifact("a", "crates/a", "a", "lib", "crates/a/src/lib.rs", true);
    let skipped = [
        artifact("z", "crates/z", "z", "lib", "crates/z/src/lib.rs", false),
        artifact("m", "tests/m", "m", "lib", "tests/m/src/lib.rs", false),
        artifact(
            "a",
            "crates/a",
            "ex",
            "example",
            "crates/a/examples/ex.rs",
            false,
        ),
    ];
    let done = r#"{"reason":"build-finished","success":true}"#;
    let record = |lines: &[&str]| {
        units_of(
            &(lines.join("\n") + "\n"),
            &roots,
            &folder,
            &canonicalised,
            &read,
        )
    };
    let all = [
        lib.as_str(),
        unit_test.as_str(),
        skipped[0].as_str(),
        skipped[1].as_str(),
        skipped[2].as_str(),
        done,
    ];
    let found = record(&all);
    assert!(found.is_ok(), "{found:?}");
    let found = found.unwrap_or_default();
    let shape: Vec<(&str, bool)> = found
        .units
        .iter()
        .map(|unit| (unit.name.as_str(), unit.test))
        .collect();
    assert_eq!(shape, [("a", false), ("a", true)]);
    let weird = artifact("a", "crates/a", "w", "weird", "crates/a/src/lib.rs", false);
    let error = record(&[weird.as_str(), done]);
    assert!(
        error.is_err_and(|text| text.contains("a kind that the scan does not know")),
        "a kind that no list names is an error"
    );
    // A unit test that lists a test-only file is no problem; it builds no product target (R5).
    let scan: BTreeMap<PathBuf, bool> = [
        (folder.join("crates/a/src/lib.rs"), false),
        (folder.join("crates/a/src/t.rs"), true),
    ]
    .into_iter()
    .collect();
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
    let only_tests = record(&[unit_test.as_str(), done]).unwrap_or_default();
    assert!(
        compiled_problems(&folder, &only_tests, &scan, &[], later)
            .problems
            .is_empty()
    );
    assert_eq!(
        unbuilt_problems(&roots, &only_tests, &[]),
        ["the target a of alpha has no unit in the record and no entry of the unbuilt list"]
    );
    assert!(unbuilt_problems(&roots, &found, &[]).is_empty());
    // TX5: a build script's `test` cfg is a problem of the slice; other cfgs are none.
    let executed = |cfgs: &str| {
        format!(
            r#"{{"reason":"build-script-executed","package_id":"a","cfgs":[{cfgs}],"out_dir":"{}"}}"#,
            at("out")
        )
    };
    let family = folder.join("crates/a");
    let with_test =
        record(&[lib.as_str(), &executed("\"unix\",\"test\""), done]).unwrap_or_default();
    assert_eq!(
        slice_problems("host", &with_test, &family),
        ["the build script of a sets the test cfg"]
    );
    let without = record(&[
        lib.as_str(),
        &executed("\"feature=\\\"x\\\"\",\"unix\""),
        done,
    ])
    .unwrap_or_default();
    assert_eq!(without.out_dirs.len(), 1);
    assert!(slice_problems("host", &without, &family).is_empty());
}

/// A unit of the family package lists only `.rs` files under its `src` (a build script's unit and
/// a unit test are not asked, the linter's two inputs are skipped), and a product target that no
/// product unit builds needs its entry of the unbuilt list, which only a target that needs
/// features may have.
#[test]
fn a_family_unit_lists_only_sources_and_each_product_target_is_built_or_named() {
    let (_scratch, folder) = tree(&[("crates/a/src/lib.rs", "")]);
    let family = folder.join("crates/a");
    let unit = |name: &str, kinds: &[&str], test: bool, files: &[&str]| Unit {
        package: family.clone(),
        name: name.to_owned(),
        kinds: kinds.iter().map(|kind| (*kind).to_owned()).collect(),
        root: family.join("src").join(format!("{name}.rs")),
        test,
        files: files.iter().map(|name| folder.join(name)).collect(),
        outputs: Vec::new(),
    };
    let record = Record {
        units: vec![
            unit(
                "a",
                &["lib"],
                false,
                &[
                    "crates/a/src/lib.rs",
                    "crates/a/build/x.rs",
                    "crates/a/src/entry.inc",
                    "clippy.toml",
                    "Cargo.toml",
                ],
            ),
            unit("b", &["bin"], false, &["Cargo.toml", "crates/a/src/b.rs"]),
            unit(
                "build-script-build",
                &["custom-build"],
                false,
                &["crates/a/build.rs"],
            ),
            unit("a", &["lib"], true, &["crates/a/tests/t.rs"]),
        ],
        out_dirs: Vec::new(),
        test_cfgs: Vec::new(),
    };
    assert_eq!(
        family_problems(&folder, &family, &record),
        [
            "Cargo.toml is compiled into crates/a and not read by the family scan",
            "crates/a/build/x.rs is compiled into crates/a and not read by the family scan",
            "crates/a/src/entry.inc is compiled into crates/a and not read by the family scan",
        ]
    );
    let root = |name: &str, kind: &str, features: &[&str]| Root {
        package: family.clone(),
        file: family.join("src").join(format!("{name}.rs")),
        written: family.join("src").join(format!("{name}.rs")),
        package_name: "alpha".to_owned(),
        name: name.to_owned(),
        kinds: vec![kind.to_owned()],
        required_features: features.iter().map(|name| (*name).to_owned()).collect(),
        build_script: false,
    };
    let roots = [
        root("a", "lib", &[]),
        root("b", "bin", &["testing"]),
        root("c", "bin", &["testing"]),
        root("d", "lib", &[]),
        root("e", "lib", &[]),
    ];
    let built = Record {
        units: vec![
            unit("a", &["lib"], false, &[]),
            unit("c", &["bin"], false, &[]),
            unit("e", &["lib"], true, &[]),
        ],
        out_dirs: Vec::new(),
        test_cfgs: Vec::new(),
    };
    let found = unbuilt_problems(
        &roots,
        &built,
        &[
            ("alpha", "c", "bin"),
            ("alpha", "d", "lib"),
            ("alpha", "gone", "bin"),
        ],
    );
    assert_eq!(
        found,
        [
            "the target b of alpha has no unit in the record and no entry of the unbuilt list",
            "the target c of alpha has a unit and an entry of the unbuilt list",
            "the target d of alpha needs no feature, so it may not be unbuilt",
            "the target e of alpha has no unit in the record and no entry of the unbuilt list",
            "the entry of the unbuilt list for gone of alpha names no target",
        ]
    );
}
