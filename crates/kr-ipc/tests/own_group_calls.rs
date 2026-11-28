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
    let (tokens, in_tests) = (&reading.tokens, &reading.in_test);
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
            found.push(Root {
                package: directory.clone(),
                file,
                written,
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
        format!(r#"{{"id":"{id}","manifest_path":"{directory}/Cargo.toml","targets":[{targets}]}}"#)
    };
    let target = |kinds: &str, file: &str| format!(r#"{{"kind":[{kinds}],"src_path":"{file}"}}"#);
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
    assert_eq!(roots.len(), 4, "{roots:?}");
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
