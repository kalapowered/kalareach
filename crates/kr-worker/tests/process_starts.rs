//! Every process the worker's process starts, named, and the lock each start takes.
//!
//! A process that another thread starts while the receipt of a launcher's descriptors holds them
//! unmarked would inherit them, so every start of the worker takes the start lock over its creation
//! call. This holds the list of every start (`process_starts.txt`) against the source: the worker
//! crate and every local crate it links are read, each start is found, and a start that has no row,
//! a row that has no start, a start whose lock is missing or comes after its creation call, and a
//! worker source that names a path of a linked crate that starts processes outside the row's list
//! each fail the case, naming the site.
//!
//! What a start is, here. A function that holds a creation call (`.spawn(`, `.output(`, `.status(`,
//! `.exec(`, `CreateProcessW(`, `posix_spawn(`, `fork(`) and that names `Command` or makes the call
//! the platform's own. A start is keyed by the function that holds the creation call, so a start
//! that stands in a closure belongs to the function around the closure, and a start that moves to
//! another function moves its row. Code that only a test build or the `testing` feature compiles
//! (an item under `cfg(test)` or `cfg(feature = "testing")`, a file only such an item declares, and
//! the files `tests.rs` and `testing.rs`) is not read: a shipped build compiles none of it.
//!
//! Classes of the list:
//!
//! * `locked`: the function calls `inheriting`, `inheriting_by` or `inheriting_by_async` before its
//!   creation call and binds the guard to a name, so that it lives across the call (note `takes`;
//!   note `takes, dropped directly after` also wants `drop(<guard>)` as the statement that follows
//!   the creation call), or takes the guard as an argument and its caller takes the lock, holding
//!   the guard, before the word the note names (note `given: <file> <function> before <word>`).
//! * `windows-only`: a start that only Windows has. It keeps the lock that waits without a bound,
//!   and is held to the same order as a `locked` start.
//! * `linked, not called by the worker`: a start of a linked crate that the worker never reaches.
//!   The row lists the paths of that crate the worker's sources may name (note `names: ...`); a
//!   worker source that names another path of the row's module fails the case.
//! * `not a start of this process`: a call that replaces the calling process.
//!
//! What this does not hold. It reads text: it does not see a creation call that goes through a
//! function the scan does not know, a method called on a value of another type, or a path reached
//! through a glob import.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// The root of the repository.
fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

const WORKER: &str = env!("CARGO_PKG_NAME");

/// The creation calls of a start, and what each is called in the list.
const CREATION: &[(&str, &str)] = &[
    (".spawn", ".spawn"),
    (".output", ".output"),
    (".status", ".status"),
    (".exec", ".exec"),
    ("CreateProcessW", "CreateProcessW"),
    ("posix_spawn", "posix_spawn"),
    ("fork", "fork"),
    ("vfork", "fork"),
    ("forkpty", "fork"),
];

/// The calls that take the start lock.
const LOCKS: &[&str] = &["inheriting", "inheriting_by", "inheriting_by_async"];

/// The source with the text of every comment, string and character literal blanked, byte for byte,
/// so that an offset in it is an offset in the source.
fn masked(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = bytes.to_vec();
    let mut index = 0;
    let blank = |out: &mut [u8], from: usize, to: usize| {
        for byte in &mut out[from..to] {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
    };
    while index < bytes.len() {
        match bytes[index] {
            b'/' if bytes.get(index + 1) == Some(&b'/') => {
                let end = source[index..]
                    .find('\n')
                    .map_or(bytes.len(), |n| index + n);
                blank(&mut out, index, end);
                index = end;
            }
            b'/' if bytes.get(index + 1) == Some(&b'*') => {
                let mut depth = 1;
                let mut end = index + 2;
                while end < bytes.len() && depth > 0 {
                    if bytes[end..].starts_with(b"/*") {
                        depth += 1;
                        end += 2;
                    } else if bytes[end..].starts_with(b"*/") {
                        depth -= 1;
                        end += 2;
                    } else {
                        end += 1;
                    }
                }
                blank(&mut out, index, end);
                index = end;
            }
            b'r' if matches!(bytes.get(index + 1), Some(b'"' | b'#'))
                && (index == 0 || !is_word(bytes[index - 1])) =>
            {
                let mut hashes = 0;
                let mut at = index + 1;
                while bytes.get(at) == Some(&b'#') {
                    hashes += 1;
                    at += 1;
                }
                if bytes.get(at) != Some(&b'"') {
                    index += 1;
                    continue;
                }
                let closing = format!("\"{}", "#".repeat(hashes));
                let end = source[at + 1..]
                    .find(&closing)
                    .map_or(bytes.len(), |n| at + 1 + n + closing.len());
                blank(
                    &mut out,
                    at + 1,
                    end.saturating_sub(closing.len()).max(at + 1),
                );
                index = end;
            }
            b'"' => {
                let mut end = index + 1;
                while end < bytes.len() && bytes[end] != b'"' {
                    end += if bytes[end] == b'\\' { 2 } else { 1 };
                }
                blank(&mut out, index + 1, end.min(bytes.len()));
                index = end + 1;
            }
            b'\'' => {
                // A character literal closes within a few bytes; a lifetime does not.
                let closes = if bytes.get(index + 1) == Some(&b'\\') {
                    // The escaped character is skipped, so that `'\''` closes at its last quote.
                    source[index + 3..]
                        .find('\'')
                        .filter(|n| *n <= 10)
                        .map(|n| index + 3 + n)
                } else {
                    source[index + 1..].chars().next().and_then(|c| {
                        let at = index + 1 + c.len_utf8();
                        (bytes.get(at) == Some(&b'\'')).then_some(at)
                    })
                };
                if let Some(end) = closes {
                    blank(&mut out, index + 1, end);
                    index = end + 1;
                } else {
                    index += 1;
                }
            }
            _ => index += 1,
        }
    }
    String::from_utf8(out).expect("blanking keeps the text valid")
}

fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// The offsets at which `needle` stands in `text` as a whole word at its start (and at its end where
/// it ends in a word character).
fn find_all(text: &str, needle: &str) -> Vec<usize> {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(at) = text[from..].find(needle) {
        let start = from + at;
        let end = start + needle.len();
        let before_ok = !needle.as_bytes()[0].is_ascii_alphanumeric()
            && needle.as_bytes()[0] != b'_'
            || start == 0
            || !is_word(bytes[start - 1]);
        let after_ok = !is_word(*needle.as_bytes().last().expect("a needle"))
            || bytes.get(end).is_none_or(|byte| !is_word(*byte));
        if before_ok && after_ok {
            found.push(start);
        }
        from = start + 1;
    }
    found
}

/// The offset just past the `close` that matches the `open` at `at`, counting only that pair.
fn matching(text: &str, at: usize, open: u8, close: u8) -> usize {
    let bytes = text.as_bytes();
    let mut depth = 0_usize;
    let mut index = at;
    while index < bytes.len() {
        if bytes[index] == open {
            depth += 1;
        } else if bytes[index] == close {
            depth -= 1;
            if depth == 0 {
                return index + 1;
            }
        }
        index += 1;
    }
    bytes.len()
}

/// Whether a build that is not a test build and has no `testing` feature leaves out what a `cfg`
/// with this predicate guards.
fn skipped(predicate: &str) -> bool {
    let predicate: String = predicate.chars().filter(|c| !c.is_whitespace()).collect();
    if predicate == "test" || predicate == "feature=\"testing\"" {
        return true;
    }
    let arguments = |name: &str| -> Option<Vec<String>> {
        let inner = predicate
            .strip_prefix(name)?
            .strip_prefix('(')?
            .strip_suffix(')')?;
        let mut parts = Vec::new();
        let mut depth = 0_usize;
        let mut current = String::new();
        for c in inner.chars() {
            match c {
                '(' => depth += 1,
                ')' => depth -= 1,
                ',' if depth == 0 => {
                    parts.push(std::mem::take(&mut current));
                    continue;
                }
                _ => {}
            }
            current.push(c);
        }
        if !current.is_empty() {
            parts.push(current);
        }
        Some(parts)
    };
    if let Some(parts) = arguments("all") {
        return parts.iter().any(|part| skipped(part));
    }
    if let Some(parts) = arguments("any") {
        return !parts.is_empty() && parts.iter().all(|part| skipped(part));
    }
    false
}

/// One source file, read.
struct Source {
    /// The path from the repository's root.
    path: String,
    masked: String,
    /// The byte ranges that only a test build or the `testing` feature compiles.
    left_out: Vec<(usize, usize)>,
    /// The names of the files that such an item declares.
    left_out_modules: Vec<String>,
    /// Whether the whole file is left out.
    whole: bool,
}

impl Source {
    fn read(root: &Path, path: &str) -> Self {
        let raw = std::fs::read_to_string(root.join(path))
            .unwrap_or_else(|error| panic!("{path} is not read: {error}"));
        let masked = masked(&raw);
        let mut left_out = Vec::new();
        let mut left_out_modules = Vec::new();
        let mut whole = false;
        for marker in ["#![cfg(", "#[cfg("] {
            for at in find_all(&masked, marker) {
                let open = at + marker.len() - 1;
                let close = matching(&masked, open, b'(', b')');
                let predicate = &raw[open + 1..close - 1];
                if !skipped(predicate) {
                    continue;
                }
                if marker.starts_with("#!") {
                    whole = true;
                    continue;
                }
                // The item the attribute guards: past the attributes that follow it, up to its end.
                // Past the `]` that closes the attribute.
                let mut item = close + usize::from(masked[close..].starts_with(']'));
                loop {
                    let rest = masked[item..].trim_start();
                    item = masked.len() - rest.len();
                    if rest.starts_with("#[") {
                        item = matching(&masked, item + 1, b'[', b']');
                    } else {
                        break;
                    }
                }
                // The item ends at the end of its block, or at the `;` or `,` that ends it where
                // it has none, as a declaration or a field does.
                let mut depth = 0_i32;
                let mut header_end = masked.len();
                for (n, byte) in masked.as_bytes()[item..].iter().enumerate() {
                    match byte {
                        b'(' | b'[' => depth += 1,
                        b')' | b']' => depth -= 1,
                        b'{' | b';' | b',' if depth == 0 => {
                            header_end = item + n;
                            break;
                        }
                        _ => {}
                    }
                }
                let end = if masked.as_bytes().get(header_end) == Some(&b'{') {
                    matching(&masked, header_end, b'{', b'}')
                } else {
                    header_end + 1
                };
                let header = masked[item..header_end].trim();
                if masked.as_bytes().get(header_end) == Some(&b';')
                    && let Some(at) = find_all(header, "mod").first()
                {
                    let name: String = header[at + 3..]
                        .trim_start()
                        .chars()
                        .take_while(|c| c.is_alphanumeric() || *c == '_')
                        .collect();
                    left_out_modules.push(name);
                }
                left_out.push((at, end));
            }
        }
        // A file that a declaration inside a left-out item names is left out with it.
        for at in find_all(&masked, "mod") {
            let rest = masked[at + 3..].trim_start();
            let name: String = rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            if !name.is_empty()
                && rest[name.len()..].trim_start().starts_with(';')
                && left_out.iter().any(|(from, to)| *from <= at && at < *to)
                && !left_out_modules.contains(&name)
            {
                left_out_modules.push(name);
            }
        }
        Self {
            path: path.to_owned(),
            masked,
            left_out,
            left_out_modules,
            whole,
        }
    }

    fn is_left_out(&self, offset: usize) -> bool {
        self.whole
            || self
                .left_out
                .iter()
                .any(|(from, to)| *from <= offset && offset < *to)
    }
}

/// A function: its name, and where its signature and its body stand.
struct Function {
    name: String,
    from: usize,
    body: (usize, usize),
}

fn functions(source: &Source) -> Vec<Function> {
    let text = &source.masked;
    let mut found = Vec::new();
    for at in find_all(text, "fn") {
        let rest = &text[at + 2..];
        let name_start = rest.len() - rest.trim_start().len();
        let name: String = rest[name_start..]
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        if name_start == 0 || name.is_empty() {
            continue;
        }
        let mut index = at + 2 + name_start + name.len();
        let bytes = text.as_bytes();
        let mut depth = 0_i32;
        let body = loop {
            match bytes.get(index) {
                None | Some(b';') if depth == 0 => break None,
                Some(b'(' | b'[') => depth += 1,
                Some(b')' | b']') => depth -= 1,
                Some(b'{') if depth == 0 => {
                    break Some((index, matching(text, index, b'{', b'}')));
                }
                Some(b';') | Some(_) => {}
                None => break None,
            }
            index += 1;
        };
        if let Some(body) = body
            && !source.is_left_out(at)
        {
            found.push(Function {
                name,
                from: at,
                body,
            });
        }
    }
    found
}

/// One start of a process in the source.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    file: String,
    function: String,
    callee: String,
}

/// What the scan found of the starts that share a key.
struct Found {
    count: usize,
    /// Whether the function calls the lock before its first creation call.
    lock_first: bool,
    /// The name that holds the lock's guard, when the call's statement binds one: a guard that no
    /// name holds is dropped at once and does not live across the creation call.
    guard: Option<String>,
    /// Whether `drop(<the guard>)` follows the creation call's statement directly.
    dropped_directly: bool,
    /// Whether the function's signature takes the guard.
    takes_the_guard: bool,
}

/// The name that holds the guard of the lock call at `call`, or `None` when the call's statement
/// binds no name to it (`let _ = ..;`, or a call that is a statement of its own): a guard that no
/// name holds is dropped at once, and the lock is not held across the creation call.
fn guard_binding(text: &str, call: usize, floor: usize) -> Option<String> {
    let start = text[floor..call]
        .rfind([';', '{', '}'])
        .map_or(floor, |at| floor + at + 1);
    let mut statement = text[start..call].trim_start();
    while statement.starts_with("#[") {
        let close = statement.find(']')?;
        statement = statement[close + 1..].trim_start();
    }
    let pattern = statement.strip_prefix("let ")?;
    let pattern = &pattern[..pattern.find('=')?];
    pattern
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .find(|word| !word.is_empty() && !matches!(*word, "_" | "Ok" | "Some" | "mut" | "ref"))
        .map(str::to_owned)
}

/// Whether `drop(<guard>)` is the statement that follows the creation call at `creation`.
fn drops_directly_after(text: &str, creation: usize, guard: &str) -> bool {
    let Some((token, _)) = CREATION
        .iter()
        .find(|(token, _)| text[creation..].starts_with(token))
    else {
        return false;
    };
    let Some(open) = text[creation + token.len()..].find('(') else {
        return false;
    };
    let close = matching(text, creation + token.len() + open, b'(', b')');
    let Some(end) = text[close..].find(';') else {
        return false;
    };
    text[close + end + 1..]
        .trim_start()
        .starts_with(&format!("drop({guard})"))
}

/// Every start in `source`.
fn starts_in(source: &Source) -> BTreeMap<Key, Found> {
    let text = &source.masked;
    let all = functions(source);
    let mut found: BTreeMap<Key, Found> = BTreeMap::new();
    for (token, callee) in CREATION {
        for at in find_all(text, token) {
            let after = text[at + token.len()..].trim_start();
            if !after.starts_with('(') || source.is_left_out(at) {
                continue;
            }
            // The innermost function whose body holds the call.
            let Some(function) = all
                .iter()
                .filter(|function| function.body.0 <= at && at < function.body.1)
                .max_by_key(|function| function.body.0)
            else {
                continue;
            };
            let whole = &text[function.from..function.body.1];
            let platform = matches!(*callee, "CreateProcessW" | "posix_spawn" | "fork");
            if !platform && find_all(whole, "Command").is_empty() {
                continue;
            }
            let first_creation = CREATION
                .iter()
                .flat_map(|(token, _)| find_all(&text[..function.body.1], token))
                .filter(|index| *index >= function.body.0)
                .filter(|index| {
                    !source.is_left_out(*index)
                        && CREATION.iter().any(|(token, _)| {
                            text[*index..].starts_with(token)
                                && text[*index + token.len()..].trim_start().starts_with('(')
                        })
                })
                .min()
                .unwrap_or(at);
            let lock_at = LOCKS
                .iter()
                .flat_map(|lock| find_all(&text[..first_creation], lock))
                .filter(|index| {
                    *index >= function.body.0
                        && text[*index..]
                            .trim_start_matches(|c: char| c.is_alphanumeric() || c == '_')
                            .trim_start()
                            .starts_with('(')
                })
                .min();
            let lock_first = lock_at.is_some();
            let guard = lock_at.and_then(|at| guard_binding(text, at, function.body.0));
            let dropped_directly = guard
                .as_deref()
                .is_some_and(|name| drops_directly_after(text, first_creation, name));
            let signature = &text[function.from..function.body.0];
            let key = Key {
                file: source.path.clone(),
                function: function.name.clone(),
                callee: (*callee).to_owned(),
            };
            let entry = found.entry(key).or_insert(Found {
                count: 0,
                lock_first,
                guard,
                dropped_directly,
                takes_the_guard: signature.contains("StartGuard"),
            });
            entry.count += 1;
        }
    }
    found
}

/// A row of the list.
struct Row {
    file: String,
    function: String,
    callee: String,
    count: usize,
    class: String,
    note: String,
}

fn rows(text: &str) -> (Vec<Row>, Vec<Vec<String>>) {
    let mut rows = Vec::new();
    let mut receipts = Vec::new();
    for (number, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let fields: Vec<String> = line
            .split(" | ")
            .map(|field| field.trim().to_owned())
            .collect();
        if fields[0] == "receipt" {
            receipts.push(fields[1..].to_vec());
            continue;
        }
        assert_eq!(
            fields.len(),
            6,
            "line {} of process_starts.txt has {} fields, not six",
            number + 1,
            fields.len()
        );
        rows.push(Row {
            file: fields[0].clone(),
            function: fields[1].clone(),
            callee: fields[2].clone(),
            count: fields[3].parse().expect("a count"),
            class: fields[4].clone(),
            note: fields[5].clone(),
        });
    }
    (rows, receipts)
}

/// The local crates the worker links, by name and directory, from the dependency sections of each
/// manifest: the worker's own, and those of every local crate it reaches.
fn linked_crates(root: &Path) -> Vec<String> {
    let mut seen: Vec<String> = Vec::new();
    let mut pending = vec![WORKER.to_owned()];
    while let Some(name) = pending.pop() {
        if seen.contains(&name) {
            continue;
        }
        let manifest = std::fs::read_to_string(root.join("crates").join(&name).join("Cargo.toml"))
            .unwrap_or_else(|error| panic!("the manifest of {name} is not read: {error}"));
        let mut in_dependencies = false;
        for line in manifest.lines() {
            let line = line.trim();
            if line.starts_with('[') {
                in_dependencies = line == "[dependencies]"
                    || (line.starts_with("[target.") && line.ends_with(".dependencies]"));
                continue;
            }
            if in_dependencies && line.starts_with("kr-") {
                let dependency: String = line
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
                    .collect();
                if root.join("crates").join(&dependency).is_dir() {
                    pending.push(dependency);
                }
            }
        }
        seen.push(name);
    }
    seen.sort();
    seen
}

/// Every source file of a crate that its library or its worker program compiles: the files under
/// `src`, without the programs of other crates (`src/bin`, which a dependency does not link).
fn files_of(root: &Path, name: &str) -> Vec<String> {
    fn walk(directory: &Path, out: &mut Vec<PathBuf>) {
        let mut entries: Vec<_> = std::fs::read_dir(directory)
            .expect("a directory is read")
            .map(|entry| entry.expect("an entry").path())
            .collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                out.push(path);
            }
        }
    }
    let source = root.join("crates").join(name).join("src");
    let mut files = Vec::new();
    walk(&source, &mut files);
    files
        .into_iter()
        .filter_map(|path| {
            let relative = path.strip_prefix(root).ok()?.to_string_lossy().into_owned();
            let inside = path
                .strip_prefix(&source)
                .ok()?
                .to_string_lossy()
                .into_owned();
            // A dependency's own programs are not linked into the worker; the worker's are the worker.
            (name == WORKER || !inside.starts_with("bin/")).then_some(relative)
        })
        .collect()
}

/// Whether a source file is one that only a test build or the `testing` feature compiles, by its
/// name or by the declaration of the module it holds. A declaration is matched by the crate and the
/// module's name, wherever in the crate the declaration stands.
fn is_testing_file(path: &str, declared: &BTreeSet<String>) -> bool {
    let parts: Vec<&str> = path.split('/').collect();
    let file = parts.last().copied().unwrap_or_default();
    let stem = file.trim_end_matches(".rs");
    let module = if stem == "mod" && parts.len() >= 2 {
        parts[parts.len() - 2]
    } else {
        stem
    };
    let krate = parts.get(1).copied().unwrap_or_default();
    stem == "tests"
        || stem == "testing"
        || parts
            .iter()
            .any(|part| *part == "tests" || *part == "testing")
        || declared.contains(&format!("{krate}/{module}"))
}

/// Everything the scan read and found.
struct Scan {
    sources: Vec<Source>,
    starts: BTreeMap<Key, Found>,
}

fn scan(root: &Path) -> Scan {
    let crates = linked_crates(root);
    let mut paths: Vec<String> = Vec::new();
    for name in &crates {
        paths.extend(files_of(root, name));
    }
    // A file that a guarded declaration names is left out with the item.
    let mut declared: BTreeSet<String> = BTreeSet::new();
    for path in &paths {
        let source = Source::read(root, path);
        let krate = path.split('/').nth(1).unwrap_or_default();
        for module in &source.left_out_modules {
            declared.insert(format!("{krate}/{module}"));
        }
    }
    let mut sources = Vec::new();
    let mut starts = BTreeMap::new();
    for path in paths {
        if is_testing_file(&path, &declared) {
            continue;
        }
        let source = Source::read(root, &path);
        starts.extend(starts_in(&source));
        sources.push(source);
    }
    Scan { sources, starts }
}

/// The module path of a source file inside its crate, such as `host::startup`.
fn module_of(file: &str) -> Option<(String, String)> {
    let rest = file.strip_prefix("crates/")?;
    let (name, inside) = rest.split_once("/src/")?;
    let inside = inside.trim_end_matches(".rs");
    let inside = inside.strip_suffix("/mod").unwrap_or(inside);
    Some((name.replace('-', "_"), inside.replace('/', "::")))
}

/// The names that `source` gives of paths under `prefix` (a crate and a module path), each as the
/// full path that follows it: `prefix::Name`, or each name of `prefix::{A, B}`.
fn names_under(source: &Source, prefix: &str) -> Vec<String> {
    let text = &source.masked;
    let mut named = Vec::new();
    for at in find_all(text, prefix) {
        if source.is_left_out(at) {
            continue;
        }
        let rest = &text[at + prefix.len()..];
        let Some(rest) = rest.strip_prefix("::") else {
            named.push(prefix.to_owned());
            continue;
        };
        if rest.starts_with('{') {
            let end = matching(rest, 0, b'{', b'}');
            for part in rest[1..end - 1].split(',') {
                let name = part.trim();
                if !name.is_empty() {
                    named.push(format!("{prefix}::{name}"));
                }
            }
        } else {
            let name: String = rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            named.push(format!("{prefix}::{name}"));
        }
    }
    named
}

/// The text of the function `name` in `source`.
fn function_text<'a>(source: &'a Source, name: &str) -> Option<&'a str> {
    let all = functions(source);
    let function = all.iter().find(|function| function.name == name)?;
    Some(&source.masked[function.from..function.body.1])
}

/// Where in `text` the first call to the lock stands.
fn first_lock(text: &str) -> Option<usize> {
    LOCKS
        .iter()
        .flat_map(|lock| find_all(text, lock))
        .filter(|index| {
            text[*index..]
                .trim_start_matches(|c: char| c.is_alphanumeric() || c == '_')
                .trim_start()
                .starts_with('(')
        })
        .min()
}

/// The disagreements between the list and the source.
fn disagreements(scan: &Scan, rows: &[Row], receipts: &[Vec<String>]) -> Vec<String> {
    let mut problems = Vec::new();
    let mut listed: BTreeMap<Key, &Row> = BTreeMap::new();
    for row in rows {
        listed.insert(
            Key {
                file: row.file.clone(),
                function: row.function.clone(),
                callee: row.callee.clone(),
            },
            row,
        );
    }
    for (key, found) in &scan.starts {
        let Some(row) = listed.get(key) else {
            problems.push(format!(
                "a start with no row: {} | {} | {} | {}",
                key.file, key.function, key.callee, found.count
            ));
            continue;
        };
        if row.count != found.count {
            problems.push(format!(
                "{} {} {}: the row says {} start(s), the source has {}",
                key.file, key.function, key.callee, row.count, found.count
            ));
        }
        match row.class.as_str() {
            "locked" | "windows-only" => {
                if let Some(given) = row.note.strip_prefix("given: ") {
                    let parts: Vec<&str> = given.split(' ').collect();
                    if parts.len() != 4 || parts[2] != "before" {
                        problems.push(format!(
                            "{} {}: the note `{}` is not `given: <file> <function> before <word>`",
                            key.file, key.function, row.note
                        ));
                        continue;
                    }
                    if !found.takes_the_guard {
                        problems.push(format!(
                            "{} {}: a locked start whose lock is its caller's does not take the \
                             guard as an argument",
                            key.file, key.function
                        ));
                    }
                    let caller = scan.sources.iter().find(|source| source.path == parts[0]);
                    let text = caller.and_then(|source| function_text(source, parts[1]));
                    match text {
                        None => problems.push(format!(
                            "{} {}: the caller {} in {} is not found",
                            key.file, key.function, parts[1], parts[0]
                        )),
                        Some(text) => {
                            let lock = first_lock(text);
                            let word = find_all(text, parts[3]).into_iter().min();
                            if lock.is_none() || word.is_none() || lock > word {
                                problems.push(format!(
                                    "{} {}: the lock is not taken before `{}` in {} of {}",
                                    key.file, key.function, parts[3], parts[1], parts[0]
                                ));
                            } else if lock.is_some_and(|at| guard_binding(text, at, 0).is_none()) {
                                problems.push(format!(
                                    "{} {}: no name holds the lock's guard in {} of {}",
                                    key.file, key.function, parts[1], parts[0]
                                ));
                            }
                        }
                    }
                } else if row.note.starts_with("unlocked: ") {
                    // A start that takes no lock, with the reason in the note.
                } else {
                    if !found.lock_first {
                        problems.push(format!(
                            "{} {} {}: the function lacks the start lock before its creation call",
                            key.file, key.function, key.callee
                        ));
                    } else if found.guard.is_none() {
                        problems.push(format!(
                            "{} {} {}: no name holds the lock's guard, so it is dropped before the \
                             creation call",
                            key.file, key.function, key.callee
                        ));
                    }
                    if row.note == "takes, dropped directly after" && !found.dropped_directly {
                        problems.push(format!(
                            "{} {} {}: the guard is not dropped directly after the creation call",
                            key.file, key.function, key.callee
                        ));
                    }
                }
            }
            "linked, not called by the worker" | "not a start of this process" => {}
            other => problems.push(format!(
                "{} {}: the class `{other}` is not known",
                key.file, key.function
            )),
        }
    }
    for (key, row) in &listed {
        if !scan.starts.contains_key(key) {
            problems.push(format!(
                "a row with no start: {} | {} | {} | {}",
                key.file, key.function, key.callee, row.count
            ));
        }
    }

    // The worker names no path of a linked crate's module that starts processes, except the paths
    // the row lists.
    let mut allowed: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for row in rows
        .iter()
        .filter(|row| row.class == "linked, not called by the worker")
    {
        let Some((krate, module)) = module_of(&row.file) else {
            problems.push(format!("{}: not a file of a local crate", row.file));
            continue;
        };
        let Some(names) = row.note.strip_prefix("names:") else {
            continue;
        };
        let entry = allowed.entry(format!("{krate}::{module}")).or_default();
        for name in names.trim().split(", ") {
            if !name.is_empty() {
                entry.insert(name.to_owned());
            }
        }
    }
    for source in scan
        .sources
        .iter()
        .filter(|source| source.path.starts_with("crates/kr-worker/"))
    {
        for (module, names) in &allowed {
            for named in names_under(source, module) {
                if !names.contains(&named) {
                    problems.push(format!(
                        "{} names {named}, a path of a linked crate that starts processes and \
                         that the worker does not call",
                        source.path
                    ));
                }
            }
        }
    }

    // The receipt takes the guard before its one read, closes nothing under it, drops its buffer
    // and marks every descriptor inside the closure, so before the guard is dropped.
    for receipt in receipts {
        let [file, receive, take] = &receipt[..] else {
            problems.push(
                "a receipt row is not `receipt | <file> | <function> | <function>`".to_owned(),
            );
            continue;
        };
        let Some(source) = scan.sources.iter().find(|source| &source.path == file) else {
            problems.push(format!("the receipt's file {file} was not read"));
            continue;
        };
        let (Some(receive_text), Some(take_text)) =
            (function_text(source, receive), function_text(source, take))
        else {
            problems.push(format!(
                "{file}: the receipt functions {receive} and {take} are not found"
            ));
            continue;
        };
        let guard = find_all(receive_text, "inheriting_by_async")
            .into_iter()
            .min();
        let read = find_all(receive_text, "try_io").into_iter().min();
        match (guard, read) {
            (Some(guard), Some(read)) if guard < read => {
                // From the guard's taking to its drop: no `close` and no other drop.
                let dropped = find_all(&receive_text[guard..], "drop")
                    .into_iter()
                    .map(|at| guard + at)
                    .find(|at| receive_text[*at..].starts_with("drop(guard)"));
                match dropped {
                    Some(end) if end > read => {
                        let between = &receive_text[guard..end];
                        if !find_all(between, "close").is_empty()
                            || !find_all(between, "drop").is_empty()
                        {
                            problems.push(format!(
                                "{file} {receive}: a descriptor is closed or dropped between the \
                                 guard's taking and its drop"
                            ));
                        }
                    }
                    _ => problems.push(format!(
                        "{file} {receive}: the guard is not dropped after the read"
                    )),
                }
            }
            _ => problems.push(format!(
                "{file} {receive}: the guard is not taken before the read"
            )),
        }
        if !find_all(receive_text, "try_io").is_empty()
            && find_all(receive_text, &format!("{take}(")).is_empty()
        {
            problems.push(format!(
                "{file} {receive}: the read does not run `{take}`, which holds the buffer"
            ));
        }
        if !find_all(receive_text, "fcntl_setfd").is_empty() {
            problems.push(format!(
                "{file} {receive}: a descriptor is marked outside the closure"
            ));
        }
        let drained = find_all(take_text, "drain").into_iter().min();
        let marked = find_all(take_text, "fcntl_setfd").into_iter().max();
        if drained.is_none() || marked.is_none() || marked < drained {
            problems.push(format!(
                "{file} {take}: the descriptors are not marked after they are taken, inside the \
                 closure"
            ));
        }
    }
    problems
}

/// KR-REQ-11.26: every start of a process in the worker and the local crates it links has a row, and
/// each start the worker makes takes the start lock before its creation call.
///
/// The scan is shown to have read the sites first, so that a scan that reads nothing does not pass
/// for a list that agrees with the source.
#[test]
fn kr_req_11_26_every_start_of_a_process_is_listed_and_takes_the_start_lock() {
    let root = repository();
    let scan = scan(&root);
    for file in [
        "crates/kr-worker/src/broker/server/unix.rs",
        "crates/kr-worker/src/pty/spawn.rs",
        "crates/kr-worker/src/acp/receipt.rs",
        "crates/kr-shell-integration/src/host/startup.rs",
        "crates/kr-ipc/src/install.rs",
    ] {
        assert!(
            scan.sources.iter().any(|source| source.path == file),
            "the scan did not read {file}"
        );
    }
    assert!(
        scan.starts
            .keys()
            .any(|key| key.file == "crates/kr-worker/src/pty/spawn.rs" && key.function == "start"),
        "the scan found no start of the root shell"
    );
    let text = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/process_starts.txt"),
    )
    .expect("the list is read");
    let (rows, receipts) = rows(&text);
    let problems = disagreements(&scan, &rows, &receipts);
    let mut message = String::new();
    for problem in &problems {
        let _ = writeln!(message, "{problem}");
    }
    assert!(
        problems.is_empty(),
        "{} disagreement(s) between the list and the source:\n{message}",
        problems.len()
    );
}
