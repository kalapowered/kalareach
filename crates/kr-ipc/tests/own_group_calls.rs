//! The calls that can change a process's own group or session, and the roster that names them.
//!
//! The signal door compares a number with the group and the session of the process that calls it,
//! and sends a moment later. That holds only while no call changes the process's own group or
//! session between the two. This program holds the list of every place in the product's source that
//! makes such a call (`own_group_calls.txt`) against the source. The members and their targets come
//! from Cargo itself (`cargo metadata --no-deps`, which the test starts, and which reads the
//! manifests and signals and removes nothing): for each workspace member that is not under `tests`,
//! the directory of the root file of each target that is not a test, a benchmark or an example is
//! read whole, and each build script is read as a file. A file outside those directories that a
//! `#[path = ".."]` module declaration of a read file names, or a plain `mod x;` of such a file,
//! is read too; a path attribute that is not a plain literal, and one inside an inline module
//! or a block, fail the case. The companion application's native crates are members too. A case
//! compares what is read with a walk of the checkout that uses no help from Cargo.
//!
//! Items that only a test build compiles (after `#[cfg(test)]` or `#[cfg(all(test, ..))]`) are
//! read like the rest: a test that changes its group or session makes the same call. The files
//! that only such an item names (`#[cfg(test)] mod tests;`, a module that it declares by a path
//! attribute) are read as test code. Each call in test code has a test row of its own in the
//! roster, with its count and the reason `test code`; a product row does not cover it.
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
//! brought in under another name (`use .. as ..`); a call through a function pointer or in
//! parentheses; a bare `fork(` or `daemon(`, since the product has functions of those names of its
//! own; a second caller of a wrapper (a row counts the calls inside the wrapper, not the calls of
//! the wrapper); the order of calls, and WHEN each runs, which a person's read decides (a call in
//! the child's closure that a condition skips, or in a closure inside it that nothing calls, still
//! counts as in the child); a closure that is bound to a name before the `.pre_exec(` call and
//! passed by that name (its calls run in the child, but count as outside, so the scan refuses them
//! in the safe direction and the code is written with the closure in the call); a crate outside
//! the workspace. It does not read anything under a member's own `tests`, `benches` or `examples`
//! directory unless a module declaration of a read file names it, nor the members under the
//! repository's `tests` directory, the stand-ins and test programs, which are not linked with the
//! door. A plain module declared inside a file that a `#[cfg(test)] mod x;` names is not
//! followed, and the file is read as product code (the safe direction: a call in it needs a
//! product row).

#[path = "support/source_scan.rs"]
mod source_scan;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use source_scan::{Kind, Reading, Token, functions, parsed};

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
    /// Whether the target is a build script, which is read as that one file.
    build_script: bool,
}

/// The kinds of target that are compiled into a program or a library of the product.
const PRODUCT_KINDS: [&str; 8] = [
    "lib",
    "rlib",
    "dylib",
    "cdylib",
    "staticlib",
    "proc-macro",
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
            if kinds.is_empty() || !kinds.iter().all(|kind| PRODUCT_KINDS.contains(kind)) {
                return Err(format!(
                    "a target of {id} has a kind that the scan does not know: {kinds:?}"
                ));
            }
            let file = canonical(Path::new(
                target["src_path"]
                    .as_str()
                    .ok_or_else(|| format!("a target of {id} has no `src_path`"))?,
            ))?;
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
}

fn reach_from(roots: &[Root]) -> Reach {
    let mut directories: Vec<PathBuf> = Vec::new();
    let mut scripts = Vec::new();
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
    Reach {
        directories,
        scripts,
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

/// What the scan reads of the workspace at `root`, a canonical path.
fn reach_of(root: &Path) -> Result<Reach, String> {
    let json = metadata_of(root)?;
    Ok(reach_from(&roots_from(&json, root, &canonicalised)?))
}

/// The files that the module declarations of `tokens`, the tokens of `file`, name, each with
/// whether the declaration stands in an item that only a test build compiles: each
/// `#[path = ".."]` that stands on a `mod x;` (relative to the directory of `file`), each plain
/// `mod x;` of a file outside the directories read whole (`x.rs` or `x/mod.rs` in the directory of
/// `file`: a build script and a file named by a path attribute own their directory), and each plain
/// `mod x;` in an item that only a test build compiles, in any file (a root or a `mod.rs` file
/// names it in its own directory, any other file in a directory of its own name first; an inline
/// module adds its name to the directory). A path attribute that is not a plain `path = ".."` or
/// stands inside an inline module or a block, and a followed plain module that stands inside a
/// block or is not one file, are errors, since the file they name can not be told from the text.
fn declared(file: &Path, outside: bool, reading: &Reading) -> Result<Vec<(PathBuf, bool)>, String> {
    let directory = file.parent().ok_or("a source file has no directory")?;
    let stem = file
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or_default();
    let (tokens, in_tests) = (&reading.tokens, &reading.in_test);
    let mut found = Vec::new();
    // The brackets open at the token: the name of the inline module that a brace opens, or none for
    // any other brace.
    let mut braces: Vec<Option<&str>> = Vec::new();
    for (at, token) in tokens.iter().enumerate() {
        if token.is_punct('{') {
            let module = at
                .checked_sub(2)
                .filter(|&back| tokens[back].is_word("mod"))
                .and_then(|_| tokens[at - 1].word());
            braces.push(module);
        } else if token.is_punct('}') {
            braces.pop();
        }
        let named = tokens.get(at + 1).and_then(Token::word);
        let item = token.is_word("mod")
            && named.is_some()
            && tokens.get(at + 2).is_some_and(|next| next.is_punct(';'));
        if !item {
            continue;
        }
        let place = format!("{}:{}", file.display(), token.line);
        let attribute = path_attribute(tokens, at).map_err(|error| format!("{place}: {error}"))?;
        let follow = outside || in_tests[at];
        match attribute {
            Some(relative) if !braces.is_empty() => {
                return Err(format!(
                    "{place}: the path attribute {relative:?} stands inside a block or an inline module"
                ));
            }
            Some(relative) => found.push((directory.join(relative), in_tests[at])),
            None if follow => {
                let module = named.unwrap_or_default();
                let Some(nested) = braces.iter().copied().collect::<Option<Vec<&str>>>() else {
                    return Err(format!(
                        "{place}: a module that is followed is declared inside a block"
                    ));
                };
                // A root, a `mod.rs` file and a file outside the directories read whole name their
                // modules in their own directory; any other file names them in a directory of its
                // own name, and in its own directory when that holds none.
                let mut homes = vec![directory.to_path_buf()];
                if !outside && !["mod", "lib", "main"].contains(&stem) {
                    homes.insert(0, directory.join(stem));
                }
                let mut existing: Vec<PathBuf> = Vec::new();
                for home in &mut homes {
                    home.extend(&nested);
                    existing = [
                        home.join(format!("{module}.rs")),
                        home.join(module).join("mod.rs"),
                    ]
                    .into_iter()
                    .filter(|candidate| candidate.is_file())
                    .collect();
                    if !existing.is_empty() {
                        break;
                    }
                }
                match existing.as_slice() {
                    [only] => found.push((only.clone(), in_tests[at])),
                    _ => return Err(format!("{place}: the module {module} is not one file")),
                }
            }
            None => {}
        }
    }
    Ok(found)
}

/// The literal path of the attribute `#[path = ".."]` among the attributes before the `mod` at
/// `at`, if there is one; any attribute there that holds the word `path` and is not exactly that
/// form, and two such attributes, are errors.
fn path_attribute(tokens: &[Token], at: usize) -> Result<Option<String>, String> {
    let mut start = at;
    // A visibility: `pub`, or `pub(..)`.
    if start > 0 && tokens[start - 1].is_punct(')') {
        let open = opening(tokens, start - 1);
        if open > 0 && tokens[open - 1].is_word("pub") {
            start = open - 1;
        }
    } else if start > 0 && tokens[start - 1].is_word("pub") {
        start -= 1;
    }
    let mut found = None;
    while start > 1 && tokens[start - 1].is_punct(']') {
        let open = opening(tokens, start - 1);
        if open == 0 || !tokens[open - 1].is_punct('#') {
            break;
        }
        let content = &tokens[open + 1..start - 1];
        if let [name, equals, value] = content
            && name.is_word("path")
            && equals.is_punct('=')
            && let Some(relative) = value.literal()
        {
            if found.replace(relative.to_owned()).is_some() {
                return Err("two path attributes on one module".to_owned());
            }
        } else if content.iter().any(|token| token.is_word("path")) {
            return Err("a path attribute that is not a plain `path = \"..\"`".to_owned());
        }
        start = open - 1;
    }
    Ok(found)
}

/// The index of the bracket that opens the one that `tokens[close]` closes, or 0.
fn opening(tokens: &[Token], close: usize) -> usize {
    let mut depth = 0_usize;
    for at in (0..=close).rev() {
        if matches!(tokens[at].kind, Kind::Punct(')' | ']' | '}')) {
            depth += 1;
        } else if matches!(tokens[at].kind, Kind::Punct('(' | '[' | '{')) {
            depth -= 1;
            if depth == 0 {
                return at;
            }
        }
    }
    0
}

/// Every file that the scan reads, each with whether only a test build reads it: each `.rs` file
/// under the directories read whole, each build script, and each file outside them that a module
/// declaration of one of these files names. A file is read by a product build when no declaration
/// names it, or when a declaration outside a test item, in a file that a product build reads,
/// names it; every other file is read only by a test build.
fn scanned_files(reach: &Reach) -> Result<Vec<(PathBuf, bool)>, String> {
    let inside = |file: &Path| {
        reach
            .directories
            .iter()
            .any(|directory| file.starts_with(directory))
    };
    let mut files: BTreeSet<PathBuf> = BTreeSet::new();
    let mut pending: Vec<(PathBuf, bool)> = Vec::new();
    for directory in &reach.directories {
        for file in source_scan::rust_files(directory)? {
            files.insert(file.clone());
            pending.push((file, false));
        }
    }
    for script in &reach.scripts {
        if files.insert(script.clone()) {
            pending.push((script.clone(), true));
        }
    }
    // Each declaration: the file that makes it, the file it names, and whether it stands in an item
    // that only a test build compiles.
    let mut edges: Vec<(PathBuf, PathBuf, bool)> = Vec::new();
    while let Some((file, outside)) = pending.pop() {
        let text = std::fs::read_to_string(&file)
            .map_err(|error| format!("{} does not read: {error}", file.display()))?;
        let read = parsed(&file.to_string_lossy(), &text);
        for (named, in_a_test_item) in declared(&file, outside, &read)? {
            let named = canonicalised(&named)?;
            edges.push((file.clone(), named.clone(), in_a_test_item));
            if !inside(&named) && files.insert(named.clone()) {
                pending.push((named, true));
            }
        }
    }
    let named: BTreeSet<PathBuf> = edges.iter().map(|(_, named, _)| named.clone()).collect();
    let mut product: BTreeSet<PathBuf> = files.difference(&named).cloned().collect();
    while edges.iter().any(|(from, to, in_a_test_item)| {
        !in_a_test_item && product.contains(from) && product.insert(to.clone())
    }) {}
    Ok(files
        .into_iter()
        .map(|file| {
            let only = !product.contains(&file);
            (file, only)
        })
        .collect())
}

/// Every site in the product's source under `root`, a canonical path.
fn sites_of(root: &Path) -> BTreeMap<Site, Seen> {
    let root = &canonicalised(root).expect("the root resolves");
    let reach = reach_of(root).expect("the members are read");
    let mut found = BTreeMap::new();
    for (path, test_only) in scanned_files(&reach).expect("the files are read") {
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
/// crates among them) from Cargo's own list of the workspace's members, each build script, and each
/// file outside those directories that a module declaration of theirs names, and what a plain walk
/// of the checkout finds as product source is all read.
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
    let files = scanned_files(&reach).expect("the files are read");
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
    // The files that only a test build reads: the four outside files that a test module names, and
    // the modules that `#[cfg(test)] mod tests;` names (three shown: one names an outside file, and
    // two share their file name with a module of a parent directory). The roots, and the build modules that a build script names, are read by a
    // product build.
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
    // The module declarations: a path attribute is followed, a plain module only in a file outside
    // the directories read whole, and a form that cannot be told is refused.
    let script = Path::new("/r/crates/a/build.rs");
    let named = |text: &str, outside: bool| declared(script, outside, &parsed("build.rs", text));
    let guard = Ok(vec![(PathBuf::from("/r/crates/a/build/guard.rs"), false)]);
    assert_eq!(
        named("#[path = \"build/guard.rs\"] mod guard;", true),
        guard
    );
    assert_eq!(
        named("#[path = \"build/guard.rs\"] mod guard;", false),
        guard
    );
    assert_eq!(
        named("#[path = \"build/guard.rs\"] pub(crate) mod guard;", false),
        guard
    );
    assert_eq!(
        named(
            "#[cfg(unix)] #[path = \"build/guard.rs\"] mod guard;",
            false
        ),
        guard
    );
    assert_eq!(
        named(
            "#[cfg(test)] #[path = \"build/guard.rs\"] mod guard;",
            false
        ),
        Ok(vec![(PathBuf::from("/r/crates/a/build/guard.rs"), true)]),
        "the file that an item of a test build names is read, and says that only a test build reads it"
    );
    assert_eq!(named("mod inside { fn a() {} }", false), Ok(vec![]));
    assert_eq!(named("mod plain;", false), Ok(vec![]));
    let error = |text: &str, outside: bool| named(text, outside).expect_err(text);
    assert!(error("#[path = concat!(\"a\", \"b\")] mod x;", false).contains("not a plain"));
    assert!(error("#[cfg_attr(unix, path = \"x.rs\")] mod x;", false).contains("not a plain"));
    assert!(
        error("#[path = \"a.rs\"] #[path = \"b.rs\"] mod x;", false)
            .contains("two path attributes")
    );
    assert!(
        error("mod a { #[path = \"x.rs\"] mod x; }", false)
            .contains("inside a block or an inline module")
    );
    assert!(
        error("fn a() { #[path = \"x.rs\"] mod x; }", false)
            .contains("inside a block or an inline module")
    );
    assert!(error("fn a() { mod x; }", true).contains("inside a block"));
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let from_source = |text: &str| declared(&source.join("lib.rs"), true, &parsed("lib.rs", text));
    assert_eq!(
        from_source("mod signal;"),
        Ok(vec![(source.join("signal/mod.rs"), false)]),
        "a plain module of a file outside the directories read whole is `x/mod.rs` or `x.rs`"
    );
    assert!(
        from_source("mod absent_module;")
            .expect_err("absent")
            .contains("is not one file")
    );
    // A plain module in an item that only a test build compiles is followed in a file inside the
    // directories read whole too, and the file is named as read by a test build.
    let in_source =
        |name: &str, text: &str| declared(&source.join(name), false, &parsed(name, text));
    assert_eq!(
        in_source("lib.rs", "#[cfg(test)] mod signal;"),
        Ok(vec![(source.join("signal/mod.rs"), true)])
    );
    assert_eq!(
        in_source("lib.rs", "mod signal;"),
        Ok(vec![]),
        "a product module inside the directories is read by the walk"
    );
    assert_eq!(
        in_source("signal/mod.rs", "#[cfg(test)] mod send;"),
        Ok(vec![(source.join("signal/send.rs"), true)])
    );
    assert_eq!(
        in_source("signal/send.rs", "#[cfg(test)] mod leader;"),
        Ok(vec![(source.join("signal/leader.rs"), true)]),
        "a file that is not a root names its modules in its own directory or in one of its own name"
    );
    assert!(
        in_source("lib.rs", "#[cfg(test)] mod absent_module;")
            .expect_err("absent")
            .contains("is not one file")
    );
    assert_eq!(
        in_source("lib.rs", "#[cfg(test)] mod signal { mod send; }"),
        Ok(vec![(source.join("signal/send.rs"), true)]),
        "an inline module adds its name to the directory of the modules it holds"
    );
    assert!(
        in_source(
            "lib.rs",
            "#[cfg(test)] mod signal { mod inner { mod send; } }"
        )
        .expect_err("two levels")
        .contains("is not one file")
    );
    assert!(
        in_source("lib.rs", "#[cfg(test)] fn a() { mod signal; }")
            .expect_err("block")
            .contains("inside a block")
    );
    // A test attribute on a field does not make the module after it a test module.
    assert_eq!(
        from_source("struct S { #[cfg(test)] f: u8 }\nmod signal;"),
        Ok(vec![(source.join("signal/mod.rs"), false)]),
        "a module after a field that carries a test attribute is a product module"
    );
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
    ] {
        assert_eq!(
            source_scan::read_tokens(&text).map(|tokens| tokens.len()),
            Err(reason),
            "`{text}`"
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
