//! Every way into the observation lane's state is named, and a writer that acts for a registration
//! takes the ticket that proves it.
//!
//! `lane_tickets.txt` gives each `pub` function of the lane, and each function of `observation.rs`
//! that reaches the state with no comparison, one class. A function with no line, a line with no
//! function, and a function whose text does not fit its class each fail the case, and so does a
//! ticket made anywhere but in the functions that issue one. The scan reads source text: it checks
//! the structure the rule needs, not what a function does. The lock sits in the `guard` module
//! alone, so a function outside it has no path to the state but its two entries.
//!
//! The window table's surface is not rostered here: it keeps its own rules. The replay's own
//! functions stand as `pending`, each with the part that removes the line.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

const SOURCE: &str = include_str!("../src/broker/observation.rs");
const ROSTER: &str = include_str!("lane_tickets.txt");

/// The part of the fix this tree is at. A `pending` line names the part that removes it, and fails
/// once the tree has reached that part.
const CURRENT_PART: &str = "P1b";
const PARTS: &[&str] = &["P1a", "P1b", "P1c", "P1d", "P2", "P3", "P4", "P5"];

/// The types that a function of class `issue` returns and a function of class `read` does not.
const TICKET_TYPES: &[&str] = &[
    "Ticket",
    "RestoreTicket",
    "CheckpointTicket",
    "Offer",
    "Owed",
];
const CLASSES: &[&str] = &[
    "issue", "ticket", "end", "queue", "link", "section", "read", "hook", "pending",
];
const NEEDS_REASON: &[&str] = &["end", "queue", "link", "section"];
/// The classes that may reach the state with `unchecked(`.
const MAY_BE_UNCHECKED: &[&str] = &[
    "issue", "pending", "end", "queue", "link", "section", "read",
];
/// The functions that may make a ticket.
const ISSUERS: &[&str] = &[
    "set_ready",
    "set_ready_for_rebuild",
    "set_ready_for_replay",
    "begin_checkpoint",
    "rebuilds_due",
    "owing",
    "offerable",
    "replaying",
];
const GUARD_ENTRIES: &[&str] = &["new", "with_current", "unchecked"];

struct Function {
    name: String,
    public: bool,
    lane: bool,
    gated: bool,
    line: usize,
    signature: String,
    body: String,
}

struct Entry {
    class: String,
    rest: String,
}

fn words(text: &str) -> Vec<&str> {
    text.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|word| !word.is_empty())
        .collect()
}

/// The `guard` module's lines and the rest of the file, by line.
fn guard_region(lines: &[&str]) -> (usize, usize) {
    let start = lines
        .iter()
        .position(|line| *line == "mod guard {")
        .expect("observation.rs has a `guard` module");
    let end = lines[start..]
        .iter()
        .position(|line| *line == "}")
        .expect("the `guard` module ends")
        + start;
    (start, end)
}

/// The function name that a line declares, with whether it is `pub`, when it declares one.
fn declared(line: &str) -> Option<(String, bool)> {
    let trimmed = line.trim_start();
    let public = trimmed.starts_with("pub ") || trimmed.starts_with("pub(");
    let mut rest = trimmed;
    if public {
        // `pub` stands alone or carries a path to its closing parenthesis: `pub(in crate::broker)`.
        rest = match rest.strip_prefix("pub(") {
            Some(restricted) => restricted
                .split_once(')')
                .map_or("", |(_, rest)| rest.trim_start()),
            None => rest.strip_prefix("pub ").unwrap_or(rest),
        };
    }
    for qualifier in ["async ", "const ", "unsafe "] {
        rest = rest.strip_prefix(qualifier).unwrap_or(rest);
    }
    let name = rest.strip_prefix("fn ")?;
    let end = name.find(|c: char| !(c.is_alphanumeric() || c == '_'))?;
    Some((name[..end].to_owned(), public))
}

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// The type that an `impl` line is for, by the last segment of its path: `impl super::ObservationLane {`
/// and `impl Debug for ObservationLane {` are both for `ObservationLane`.
fn impl_type(line: &str) -> Option<String> {
    let mut rest = line.trim_start().strip_prefix("impl")?;
    if !(rest.starts_with(' ') || rest.starts_with('<')) {
        return None;
    }
    if rest.starts_with('<') {
        rest = rest.split_once('>')?.1;
    }
    let rest = rest.split('{').next().unwrap_or("");
    let named = rest.rsplit_once(" for ").map_or(rest, |(_, ty)| ty);
    let word = named.split_whitespace().next()?;
    let path = word.split('<').next().unwrap_or(word);
    Some(path.rsplit("::").next().unwrap_or(path).to_owned())
}

/// For each line, the `impl` block it is in, as the block's indent and the type it is for. A block is
/// read at any indent: a child module's `impl super::ObservationLane` is a block of the lane.
fn impl_context(lines: &[&str]) -> Vec<Option<(usize, String)>> {
    let mut open: Option<(usize, String)> = None;
    let mut context = Vec::with_capacity(lines.len());
    for line in lines {
        if let Some(ty) = impl_type(line) {
            open = Some((indent_of(line), ty));
        }
        context.push(open.clone());
        if open
            .as_ref()
            .is_some_and(|(indent, _)| line.trim() == "}" && indent_of(line) == *indent)
        {
            open = None;
        }
    }
    context
}

/// Every function of `source` outside the `guard` module, at any indent, with its signature and its
/// text up to the next function. A function is a method of the lane when it stands one level inside
/// an `impl` block for the lane.
fn functions(source: &str) -> Vec<Function> {
    let lines: Vec<&str> = source.lines().collect();
    let (guard_start, guard_end) = guard_region(&lines);
    let context = impl_context(&lines);
    let mut starts = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        if index >= guard_start && index <= guard_end {
            continue;
        }
        if let Some((name, public)) = declared(line) {
            let gated = lines[index.saturating_sub(3)..index]
                .iter()
                .any(|before| before.contains("cfg(feature = \"testing\")"));
            let lane = context[index].as_ref().is_some_and(|(indent, ty)| {
                ty == "ObservationLane" && indent_of(line) == indent + 4
            });
            starts.push((index, name, public, lane, gated));
        }
    }
    let mut found = Vec::new();
    for (at, (index, name, public, lane, gated)) in starts.iter().enumerate() {
        let mut end = starts.get(at + 1).map_or(lines.len(), |next| next.0);
        // A body stops where the `guard` module begins: the module's text is not the function's.
        if *index < guard_start {
            end = end.min(guard_start);
        }
        let body = lines[*index..end].join("\n");
        let signature = body.split('{').next().unwrap_or("").replace('\n', " ");
        found.push(Function {
            name: name.clone(),
            public: *public,
            lane: *lane,
            gated: *gated,
            line: index + 1,
            signature,
            body,
        });
    }
    found
}

fn roster(text: &str) -> (BTreeMap<String, Entry>, Vec<String>, Vec<String>) {
    let mut entries = BTreeMap::new();
    let mut guard = Vec::new();
    let mut problems = Vec::new();
    for line in text
        .lines()
        .filter(|l| !l.starts_with('#') && !l.is_empty())
    {
        let mut fields = line.splitn(3, ' ');
        let (first, second) = (fields.next().unwrap_or(""), fields.next().unwrap_or(""));
        let rest = fields.next().unwrap_or("").to_owned();
        if first == "guard" {
            guard.push(second.to_owned());
        } else if !CLASSES.contains(&second) {
            problems.push(format!(
                "roster: `{first}` has the class `{second}`, which is none"
            ));
        } else if entries
            .insert(
                first.to_owned(),
                Entry {
                    class: second.to_owned(),
                    rest,
                },
            )
            .is_some()
        {
            problems.push(format!("roster: `{first}` has two lines"));
        }
    }
    (entries, guard, problems)
}

fn part_index(part: &str) -> Option<usize> {
    PARTS.iter().position(|known| *known == part)
}

/// Every finding of the roster against the source, one line each.
fn violations(source: &str, roster_text: &str) -> Vec<String> {
    let (entries, guard, mut found) = roster(roster_text);
    let all = functions(source);
    let lines: Vec<&str> = source.lines().collect();
    let (guard_start, guard_end) = guard_region(&lines);

    // The lock is in the `guard` module and nowhere else, and the roster names the module's entries.
    let outside = lines[..guard_start]
        .iter()
        .chain(&lines[guard_end..])
        .copied()
        .collect::<Vec<_>>()
        .join("\n");
    for path in ["inner.lock(", ".inner()", "fn inner("] {
        if outside.contains(path) {
            found.push(format!(
                "a function outside `guard` reaches the state by `{path}`"
            ));
        }
    }
    let inside: Vec<String> = lines[guard_start..guard_end]
        .iter()
        .filter_map(|line| declared(line))
        .map(|(name, _)| name)
        .collect();
    if inside != GUARD_ENTRIES || guard != GUARD_ENTRIES {
        found.push(format!(
            "`guard` holds {inside:?} and the roster names {guard:?}; both are {GUARD_ENTRIES:?}"
        ));
    }

    for function in &all {
        let at = format!("observation.rs:{} {}", function.line, function.name);
        let touches = function.body.contains("unchecked(");
        let names_ticket = function.signature.contains("&Ticket")
            || function.signature.contains("&CheckpointTicket")
            || function.signature.contains("RestoreTicket");
        let returns: Vec<&str> = function
            .signature
            .split("->")
            .nth(1)
            .map(words)
            .unwrap_or_default();
        let returns_ticket = returns.iter().any(|word| TICKET_TYPES.contains(word));
        let listed = function.lane && function.public || touches;
        if !listed {
            continue;
        }
        let Some(entry) = entries.get(&function.name) else {
            found.push(format!("{at} has no line in the roster"));
            continue;
        };
        let class = entry.class.as_str();
        if names_ticket != (class == "ticket") {
            found.push(format!(
                "{at} is `{class}`, and it {} a ticket",
                if names_ticket { "names" } else { "names no" }
            ));
        }
        if class == "ticket" && !function.body.contains("with_current(") {
            found.push(format!("{at} is `ticket` and never calls `with_current(`"));
        }
        if touches && !MAY_BE_UNCHECKED.contains(&class) {
            found.push(format!("{at} is `{class}` and calls `unchecked(`"));
        }
        if class == "issue" && !returns_ticket {
            found.push(format!(
                "{at} is `issue` and returns none of {TICKET_TYPES:?}"
            ));
        }
        if class != "issue" && class != "pending" && returns_ticket && !names_ticket {
            found.push(format!("{at} is `{class}` and returns a ticket type"));
        }
        if class == "hook" && !function.gated {
            found.push(format!("{at} is `hook` and is not behind `testing`"));
        }
        if NEEDS_REASON.contains(&class) && entry.rest.trim().is_empty() {
            found.push(format!("{at} is `{class}` and gives no reason"));
        }
        if class == "pending" {
            let part = entry.rest.split_whitespace().next().unwrap_or("");
            match (part_index(part), part_index(CURRENT_PART)) {
                (Some(named), Some(current)) if named > current => {}
                _ => found.push(format!(
                    "{at} is `pending` for `{part}`, which is not after {CURRENT_PART}"
                )),
            }
        }
    }
    for name in entries.keys() {
        if !all.iter().any(|function| &function.name == name) {
            found.push(format!("roster: `{name}` is no function of observation.rs"));
        }
    }
    found.extend(tickets_made(source, &all));
    found
}

/// The kinds of ticket a line makes: a struct literal of a ticket type, or a `Keep(`. A definition
/// and a comment make none.
fn made_by(line: &str) -> Vec<&'static str> {
    let trimmed = line.trim_start();
    let definition = ["pub struct", "struct", "impl", "enum", "pub enum", "//"]
        .iter()
        .any(|word| trimmed.starts_with(word));
    if definition {
        return Vec::new();
    }
    ["Ticket {", "CheckpointTicket {", "RestoreTicket {", "Keep("]
        .into_iter()
        .filter(|kind| {
            trimmed.match_indices(kind).any(|(at, _)| {
                !trimmed[..at]
                    .chars()
                    .last()
                    .is_some_and(|c| c.is_alphanumeric() || c == '_')
            })
        })
        .collect()
}

/// Whether a line makes a value of its own `impl` block's type by `Self {`. A signature that returns
/// `Self` is no literal.
fn makes_self(line: &str) -> bool {
    let trimmed = line.trim_start();
    if trimmed.starts_with("//") {
        return false;
    }
    let text = trimmed.replace("-> Self {", "");
    text.match_indices("Self {").any(|(at, _)| {
        !text[..at]
            .chars()
            .last()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
    })
}

/// A ticket is made by the functions of `ISSUERS` and nowhere else. A ticket type's own `impl`
/// block makes one by `Self {` as well as by its name.
fn tickets_made(source: &str, all: &[Function]) -> Vec<String> {
    let mut found = Vec::new();
    let lines: Vec<&str> = source.lines().collect();
    let context = impl_context(&lines);
    for (index, line) in lines.iter().enumerate() {
        let mut kinds = made_by(line);
        let of_a_ticket = context[index].as_ref().is_some_and(|(_, ty)| {
            ["Ticket", "CheckpointTicket", "RestoreTicket"].contains(&ty.as_str())
        });
        if of_a_ticket && makes_self(line) {
            kinds.push("Self {");
        }
        for kind in kinds {
            let enclosing = all
                .iter()
                .take_while(|function| function.line <= index + 1)
                .last();
            if !enclosing.is_some_and(|function| ISSUERS.contains(&function.name.as_str())) {
                found.push(format!(
                    "observation.rs:{} makes `{kind}` outside the functions that issue one",
                    index + 1
                ));
            }
        }
    }
    found
}

/// The files of the worker's source other than the lane's make no ticket, and nothing here builds
/// a registration number: only the client crate does, and its tests through `for_tests`.
fn elsewhere(dir: &Path, found: &mut Vec<String>) {
    for entry in fs::read_dir(dir).expect("the source directory reads") {
        let path = entry.expect("an entry reads").path();
        if path.is_dir() {
            elsewhere(&path, found);
        } else if path.extension().is_some_and(|ext| ext == "rs")
            && !path.ends_with("broker/observation.rs")
        {
            let text = fs::read_to_string(&path).expect("a source file reads");
            // A file that does not bring in the lane's tickets may declare a `Ticket` of its own.
            let lane_tickets = text.contains("observation::") && text.contains("Ticket");
            for (index, line) in text.lines().enumerate() {
                let number = ["RegistrationNo(", "RegistrationNo::for_tests"]
                    .iter()
                    .any(|needle| line.contains(needle));
                if number || lane_tickets && !made_by(line).is_empty() {
                    found.push(format!(
                        "{}:{} makes what it may not",
                        path.display(),
                        index + 1
                    ));
                }
            }
        }
    }
}

#[test]
fn every_way_into_the_lane_is_named_and_fits_its_class() {
    let found = violations(SOURCE, ROSTER);
    assert_eq!(
        found,
        Vec::<String>::new(),
        "lane_tickets.txt and observation.rs differ"
    );
}

#[test]
fn no_other_file_makes_a_ticket_or_a_registration_number() {
    let mut found = Vec::new();
    elsewhere(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut found,
    );
    assert_eq!(found, Vec::<String>::new());
}
