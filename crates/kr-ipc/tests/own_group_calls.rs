//! The calls that can change a process's own group or session, and the roster that names them.
//!
//! The signal door compares a number with the group and the session of the process that calls it,
//! and sends a moment later. That holds only while no call changes the process's own group or
//! session between the two. This program holds the list of every place in the product's source that
//! makes such a call (`own_group_calls.txt`) against the source: each source of the crates under
//! `crates` and of the application under `apps` is read, each call of the names below is found,
//! and a call that has no row, or a row that has no call, fails the case until the roster says
//! what the call is and when it runs.
//!
//! What this holds, and what it does not. It holds the set of sites, keyed by file, function and
//! name, with a count, and the class of each. It reads names: a call made through a dependency, a
//! raw system call, a name made from parts, a name brought in under another name, a function
//! pointer and a macro are not seen. A call that only a test build compiles in (an item after
//! `#[cfg(test)]`) is not product code and is not read, and neither is anything under `tests`,
//! `benches` or `examples`, nor the test programs and stand-ins of the repository's `tests`
//! directory, which are not linked with the door. A person's read decides what each row says of
//! WHEN the call runs: this program does not see it.

#[path = "support/source_scan.rs"]
mod source_scan;

use std::collections::BTreeMap;
use std::path::Path;

use source_scan::{Token, functions, product_tokens};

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

/// One site: the file under the repository's root, the function and the name.
type Site = (String, String, String);

/// The sites of `text`, a file called `file`, each with its count and the line of its first call.
fn sites_in(file: &str, text: &str) -> BTreeMap<Site, (usize, usize)> {
    let tokens = product_tokens(text);
    let stands_in = functions(&tokens);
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
            found
                .entry((file.to_owned(), function, word.to_owned()))
                .or_insert((0, token.line))
                .0 += 1;
        }
    }
    found
}

/// The directories whose source is product code: `crates/*/src` and `apps/*/src-tauri/src`.
fn product_directories(root: &Path) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    for group in ["crates", "apps"] {
        let Ok(entries) = std::fs::read_dir(root.join(group)) else {
            continue;
        };
        for entry in entries.flatten() {
            let base = if group == "crates" {
                entry.path()
            } else {
                entry.path().join("src-tauri")
            };
            if base.join("Cargo.toml").is_file() {
                found.push(base.join("src"));
            }
        }
    }
    found.sort();
    found
}

/// Every site in the product's source under `root`.
fn sites_of(root: &Path) -> BTreeMap<Site, (usize, usize)> {
    let mut found = BTreeMap::new();
    for directory in product_directories(root) {
        for path in source_scan::rust_files(&directory) {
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
fn problems(found: &BTreeMap<Site, (usize, usize)>, roster: &Roster) -> Vec<String> {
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
    for (site, (count, line)) in found {
        match roster.sites.get(site) {
            None => wrong.push(format!(
                "{} line {line} calls {} in {}: no row",
                site.0, site.2, site.1
            )),
            Some((rostered, class)) => {
                if rostered != count {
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

/// Each form the scan reads is read on a sample, and each form it leaves out is left out.
#[test]
fn each_form_the_scan_reads_is_shown_on_a_sample() {
    let text = r#"
fn a() { rustix::process::setsid(); }
fn b(command: &mut Command) { command.process_group(0); unsafe { command.pre_exec(|| Ok(())) }; }
fn c() { libc::fork(); }
fn d() { fork(); daemon(); }
fn e() { let code = TIOCSCTTY; tcsetpgrp(fd, group); }
fn f() { let name = "setsid"; /* setpgid(0, 0) */ }
// setsid();
fn setsid() {}
#[cfg(test)]
mod tests { fn g() { setsid(); } }
#[cfg(all(test, unix))]
mod more { fn h() { setsid(); } }
#[cfg(not(test))]
fn k() { setpgid(0, 0); }
"#;
    let found: Vec<(String, String)> = sites_in("x.rs", text)
        .into_keys()
        .map(|(_, function, name)| (function, name))
        .collect();
    let want = [
        ("a", "setsid"),
        ("b", "pre_exec"),
        ("b", "process_group"),
        ("c", "fork"),
        ("e", "TIOCSCTTY"),
        ("e", "tcsetpgrp"),
        ("k", "setpgid"),
    ];
    let want: Vec<(String, String)> = want
        .iter()
        .map(|(function, name)| ((*function).to_owned(), (*name).to_owned()))
        .collect();
    assert_eq!(found, want);
}

/// Each refusal of the comparison is shown on a sample roster: a call with no row, a row with no
/// call, a wrong count, a class the kind does not allow, a kind row that is missing, and a roster
/// line that is badly formed.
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
    let missing = read_roster(&all_kinds.replace("kind | daemon", "kind | other")).expect("formed");
    assert!(
        problems(&BTreeMap::new(), &missing)
            .iter()
            .any(|line| line.contains("no kind row for daemon"))
    );
    for bad in [
        "site | x.rs | a | setsid | many | own-at-start | a note",
        "site | x.rs | a | setsid | 1 | own-at-start |",
        "kind | setsid | nothing | a note",
        "something else",
    ] {
        assert!(read_roster(bad).is_err(), "{bad}");
    }
}
