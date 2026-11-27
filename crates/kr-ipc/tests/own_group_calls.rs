//! The calls that can change a process's own group or session, and the roster that names them.
//!
//! The signal door compares a number with the group and the session of the process that calls it,
//! and sends a moment later. That holds only while no call changes the process's own group or
//! session between the two. This program holds the list of every place in the product's source that
//! makes such a call (`own_group_calls.txt`) against the source. It reads the key `members` of the
//! table `[workspace]` in the root manifest, as TOML, and the `src` directory of each member that
//! is not under `tests` (a glob among the members, or a manifest without the key, fails):
//! the crates under `crates`, the companion application and its native platform and preview
//! crates. Each call of the names below is found, and a call that has no row, or a row that has no
//! call, fails the case until the roster says what the call is and when it runs.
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
//! the workspace. It does not read a call that only a test build compiles in (an item
//! after `#[cfg(test)]`), anything under a member's `tests`, `benches` or `examples`, nor the
//! members under the repository's `tests` directory, the stand-ins and test programs, which are
//! not linked with the door.

#[path = "support/source_scan.rs"]
mod source_scan;

use std::collections::BTreeMap;
use std::path::Path;

use source_scan::{Kind, Token, functions, product_tokens};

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
    /// How many calls.
    count: usize,
    /// The line of the first.
    line: usize,
    /// How many of the calls of a name in [`GROUP_CHANGERS`] stand outside the closure of every `.pre_exec(` call.
    outside: usize,
}

/// The sites of `text`, a file called `file`.
fn sites_in(file: &str, text: &str) -> BTreeMap<Site, Seen> {
    let tokens = product_tokens(file, text);
    let stands_in = functions(&tokens);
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
        .map(|(at, _)| (at + 1, source_scan::closing(&tokens, at + 1)))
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
                    line: token.line,
                    outside: 0,
                });
            seen.count += 1;
            if GROUP_CHANGERS.contains(&word) && !in_a_child {
                seen.outside += 1;
            }
        }
    }
    found
}

/// The paths that the key `members` of the table `[workspace]` in the root manifest `manifest`
/// names, in order. The manifest is read as TOML, so no other key that holds those letters
/// (`default-members`, the key of another table), no comment and no string elsewhere is read. A
/// manifest that is not TOML, one without that key, an entry that is not a string and a glob are
/// errors: this scan does not expand a glob, and a member that it cannot read must not be skipped.
fn members(manifest: &str) -> Result<Vec<String>, String> {
    let table: toml::Table = manifest
        .parse()
        .map_err(|error| format!("the root manifest is not TOML: {error}"))?;
    let list = table
        .get("workspace")
        .and_then(toml::Value::as_table)
        .and_then(|workspace| workspace.get("members"))
        .and_then(toml::Value::as_array)
        .ok_or("the root manifest has no `members` list in its `[workspace]` table")?;
    let mut found = Vec::new();
    for entry in list {
        let Some(member) = entry.as_str() else {
            return Err(format!("a workspace member is not a string: {entry}"));
        };
        if member.contains(['*', '?', '[']) {
            return Err(format!(
                "the workspace member {member} is a glob, which this scan does not expand"
            ));
        }
        found.push(member.to_owned());
    }
    if found.is_empty() {
        return Err("the workspace names no member".to_owned());
    }
    Ok(found)
}

/// The directories whose source is product code: the `src` directory of each workspace member that
/// is not under `tests`. A member without one is a fault of the scan, not a member to skip.
fn product_directories(root: &Path) -> Result<Vec<std::path::PathBuf>, String> {
    let manifest = std::fs::read_to_string(root.join("Cargo.toml"))
        .map_err(|error| format!("the root manifest does not read: {error}"))?;
    let mut found = Vec::new();
    for member in members(&manifest)? {
        if member.starts_with("tests/") {
            continue;
        }
        let source = root.join(&member).join("src");
        if !source.is_dir() {
            return Err(format!(
                "the workspace member {member} has no src directory"
            ));
        }
        found.push(source);
    }
    Ok(found)
}

/// Every site in the product's source under `root`.
fn sites_of(root: &Path) -> BTreeMap<Site, Seen> {
    let mut found = BTreeMap::new();
    for directory in product_directories(root).expect("the members are read") {
        for path in source_scan::rust_files(&directory).expect("a member directory reads") {
            let file = path
                .strip_prefix(root)
                .expect("a file under the root")
                .to_string_lossy()
                .into_owned();
            let text = std::fs::read_to_string(&path).expect("a source file reads");
            found.extend(sites_in(&file, &text));
        }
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
            _ => return Err(format!("{place}: not a kind row or a site row with a note")),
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
            line,
            outside,
        } = *seen;
        match roster.sites.get(site) {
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
        .filter(|site| !found.contains_key(*site))
    {
        wrong.push(format!(
            "row {} {} {}: no such call",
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

/// The scan reads the `src` directory of each workspace member that is not under `tests`, the
/// companion application's native crates among them, and the list of members is read from the root
/// manifest's text.
#[test]
fn the_scan_reads_every_workspace_member_outside_tests() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let directories = product_directories(&root).expect("the members are read");
    let names: Vec<String> = directories
        .iter()
        .map(|directory| {
            directory
                .strip_prefix(&root)
                .expect("a directory under the root")
                .to_string_lossy()
                .into_owned()
        })
        .collect();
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
    let sample = "[workspace]\nresolver = \"3\"\nmembers = [\n    \"apps/a\",\n    \"crates/b\",\n    \"tests/c\",\n]\n\n[workspace.package]\nname = \"x\"\n";
    assert_eq!(
        members(sample),
        Ok(vec![
            "apps/a".to_owned(),
            "crates/b".to_owned(),
            "tests/c".to_owned()
        ])
    );
    // Only the key `members` of the table `[workspace]` is read.
    let listed =
        |text: &str| members(text).map_err(|error| error.chars().take(60).collect::<String>());
    let right = Ok(vec!["crates/right".to_owned(), "crates/more".to_owned()]);
    assert_eq!(
        listed(
            "[workspace]\ndefault-members = [\"crates/wrong\"]\nmembers = [\"crates/right\", \"crates/more\"]\n"
        ),
        right,
        "an earlier default-members array"
    );
    assert_eq!(
        listed(
            "# the members of the workspace: [\"crates/wrong\"]\n[workspace]\nmembers = [\"crates/right\", \"crates/more\"]\n"
        ),
        right,
        "an earlier comment that holds the word, with a quoted array"
    );
    assert_eq!(
        listed(
            "[workspace]\nmembers = [\n    \"crates/right\", # [\"crates/wrong\"]\n    \"crates/more\",\n]\n"
        ),
        right,
        "a comment inside the array"
    );
    assert_eq!(
        listed(
            "[package.metadata]\nmembers = [\"crates/wrong\"]\n[workspace]\nmembers = [\"crates/right\", \"crates/more\"]\n"
        ),
        right,
        "the key of another table before the workspace"
    );
    assert_eq!(
        listed("workspace.members = [\"crates/right\", \"crates/more\"]\n"),
        right,
        "the dotted key"
    );
    // What it refuses: a glob, a duplicate key, a manifest without the key, an entry that is not a
    // string, an empty list.
    for (text, what) in [
        ("[workspace]\nmembers = [\"crates/*\"]\n", "is a glob"),
        (
            "[workspace]\nmembers = [\"crates/a\"]\nmembers = [\"crates/b\"]\n",
            "is not TOML",
        ),
        ("[package]\nname = \"x\"\n", "has no `members` list"),
        (
            "[workspace]\ndefault-members = [\"crates/a\"]\n",
            "has no `members` list",
        ),
        ("[workspace]\nmembers = [1]\n", "is not a string"),
        ("[workspace]\nmembers = []\n", "names no member"),
    ] {
        let error = members(text).expect_err(text);
        assert!(
            error.contains(what),
            "`{text}` is refused with `{what}`, not `{error}`"
        );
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
"#;
    let sites = sites_in("x.rs", text);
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
    let found = sites_in("x.rs", "fn a() { setsid(); }");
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
    );
    let both = with(
        "site | x.rs | a | setsid | 1 | child-only | a note\nsite | x.rs | a | pre_exec | 1 | child-only | a note\n",
    );
    assert!(problems(&inside, &both).is_empty());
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
            "not a kind row or a site row with a note",
        ),
        ("kind | setsid | nothing | a note", "is no class"),
        ("something else", "not a kind row or a site row with a note"),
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
