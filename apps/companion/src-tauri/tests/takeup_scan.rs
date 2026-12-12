//! What the source says about who asks for the decision that takes a pairing up.
//!
//! The phone's entry code (`start_with_records` and the code under the phone's `cfg` in `lib.rs`)
//! cannot be built where these cases run, so this shows that each asking call stands in the text, not
//! the order the calls run in; the cases of `phone_takeup` prove the decision itself, and a real
//! phone proves the order.

use std::path::{Path, PathBuf};

/// The source folder of the application's native side.
fn source_folder() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}

/// The text of the source file `name`, from the source folder.
fn source(name: &str) -> String {
    std::fs::read_to_string(source_folder().join(name)).expect("a readable source file")
}

/// The text of the function that starts at `signature` in `text`, to the line that closes it at the
/// signature's own indentation (a lone brace at the start of a line, as the formatter writes it).
fn function<'a>(text: &'a str, signature: &str) -> &'a str {
    let start = text
        .find(signature)
        .unwrap_or_else(|| panic!("{signature} is in the source"));
    let rest = &text[start..];
    let end = rest.find("\n}\n").expect("the function ends");
    &rest[..end]
}

/// Every Rust file under `dir`.
fn files(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("a readable directory") {
        let path = entry.expect("an entry").path();
        if path.is_dir() {
            files(&path, found);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            found.push(path);
        }
    }
}

/// The code lines of every source file that hold `needle`, as the file's name and the line.
fn lines_with(needle: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    files(&source_folder(), &mut found);
    let mut lines = Vec::new();
    for path in found {
        let text = std::fs::read_to_string(&path).expect("a readable file");
        for line in text.lines() {
            if line.contains(needle) && !line.trim_start().starts_with("//") {
                lines.push((path.display().to_string(), line.trim().to_owned()));
            }
        }
    }
    lines
}

/// The start asks for the decision where the law wants it, and so does every change of the pairing:
/// the one on a phone that has just paired, and the end of an attempt that a stop or a start leaves.
/// The open asks on a phone always, and on a computer only where the choice of host could not be
/// read. All of them only wake the slot; the decision reads the records itself.
#[test]
fn the_start_and_each_change_of_a_pairing_ask_for_the_decision() {
    let lib = source("lib.rs");
    let start = function(&lib, "fn start_with_records(");
    assert_eq!(
        start.matches("takeup().wake()").count(),
        1,
        "the start asks for the decision in one place: {start}"
    );
    let before_wake = &start[..start
        .find("takeup().wake()")
        .expect("the start wakes the decision")];
    let condition = &before_wake[before_wake
        .rfind("if ")
        .expect("the start's wake is under a condition")..];
    assert!(
        condition.starts_with("if decides_at_the_open("),
        "the start's wake stands under the question of the open: {start}"
    );
    let open = function(&lib, "pub fn decides_at_the_open(");
    let answer = open
        .split_once('{')
        .expect("the question of the open has a body")
        .1
        .trim_start();
    assert!(
        answer.starts_with("cfg!(mobile)"),
        "a phone's start wakes the decision whatever it reads: {open}"
    );
    assert!(
        answer.contains("host_in_use().is_err()"),
        "a computer's start wakes it once where the choice could not be read: {open}"
    );

    let pairing = function(&lib, "pub fn start_pairing<");
    assert!(
        pairing.contains("takeup().wake()"),
        "each change of the pairing wakes the decision: {pairing}"
    );
    assert!(
        pairing.contains("takeup::start(app)"),
        "the one task that decides is started where the device is stored: {pairing}"
    );
}

/// The return asks through one function, and the decision's pace belongs to it: the entry is public
/// and is the only function the application offers for it.
#[test]
fn a_return_asks_through_one_entry() {
    let hosts = source("hosts.rs");
    assert!(
        hosts.contains("pub async fn take_up_now<R: Runtime>(app: &AppHandle<R>) {"),
        "the entry that a return calls stands as it was given"
    );
    let entries = lines_with("fn take_up_now");
    assert_eq!(
        entries.len(),
        2,
        "the entry in `hosts` and the slot's own method are the two: {entries:?}"
    );
}

/// A character that can be part of a name.
fn part(letter: char) -> bool {
    letter.is_alphanumeric() || letter == '_'
}

/// The code of a source text as one line: the comments are left out and the white space is squeezed
/// to what keeps two names apart, so that a form the formatter breaks over lines, or that is spaced
/// another way, reads as it does on one line.
fn squeezed(text: &str) -> String {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim_start)
        .filter(|line| !line.starts_with("//"))
        .map(|line| line.split(" //").next().unwrap_or_default())
        .collect();
    let joined = lines.join(" ");
    let words = joined.split_whitespace().collect::<Vec<_>>().join(" ");
    let letters: Vec<char> = words.chars().collect();
    let mut code = String::new();
    for (at, &letter) in letters.iter().enumerate() {
        let between_names = letter == ' '
            && at
                .checked_sub(1)
                .is_some_and(|before| part(letters[before]))
            && letters.get(at + 1).is_some_and(|&after| part(after));
        if letter != ' ' || between_names {
            code.push(letter);
        }
    }
    code
}

/// The last `count` characters of `text`.
fn last_chars(text: &str, count: usize) -> String {
    let mut kept: Vec<char> = text.chars().rev().take(count).collect();
    kept.reverse();
    kept.into_iter().collect()
}

/// The name of the function that the place at byte `at` of squeezed `code` stands in: the name after
/// the last `fn` before it, or none where no function comes before it.
fn enclosing(code: &str, at: usize) -> String {
    code[..at].rfind("fn ").map_or_else(String::new, |start| {
        code[start + 3..]
            .chars()
            .take_while(|&letter| part(letter))
            .collect()
    })
}

/// Every Rust file under the source folder's `folder` (the whole source folder for an empty name),
/// as its path from the source folder with the squeezed code of the file, in the order of the paths.
fn code_under(folder: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    files(&source_folder().join(folder), &mut found);
    found.sort();
    found
        .into_iter()
        .map(|path| {
            let name = path
                .strip_prefix(source_folder())
                .expect("a file under the source folder")
                .display()
                .to_string();
            let text = std::fs::read_to_string(&path).expect("a readable file");
            (name, squeezed(&text))
        })
        .collect()
}

/// What a place that names the device's memory of the host in use does with it.
#[derive(Debug, PartialEq, Eq)]
enum Take {
    /// The member of the device that holds the memory, or the one place that makes it.
    Member,
    /// The memory is taken to be read.
    Read,
    /// The memory is taken to be replaced, as the setter does.
    Setter,
    /// Any other form that names the memory: an assignment, a method of the mutex, a bare reference.
    Other,
}

/// A place under the device's folder that names the memory of the host in use.
#[derive(Debug)]
struct Place {
    /// The file, from the source folder.
    file: String,
    take: Take,
    /// The squeezed code around the place.
    form: String,
    /// The function that the place stands in.
    function: String,
}

/// Each place under the device's folder that names the memory of the host in use, which is the field
/// `in_use` of the device: a lock taken through the helper `lock` or through a method of the mutex, a
/// bare reference to it, and the member and its one construction. The record of the use file has a
/// member of the same name, which is never locked and is named through `state`, `first` or `before`
/// (and `self` in the file that defines it): those places are not the memory.
fn memory_places() -> Vec<Place> {
    let mut places = Vec::new();
    for (file, code) in code_under("device") {
        for (at, _) in code.match_indices("in_use") {
            let before = &code[..at];
            let after = &code[at + "in_use".len()..];
            let inside_a_name = before.chars().next_back().is_some_and(part)
                || after.chars().next().is_some_and(part);
            if inside_a_name {
                continue;
            }
            let form = format!(
                "{}in_use{}",
                last_chars(before, 40),
                after.chars().take(24).collect::<String>()
            );
            let take = if after.starts_with(":Mutex") {
                Take::Member
            } else if let Some(path) = before.strip_suffix('.') {
                let owner_len: usize = path
                    .chars()
                    .rev()
                    .take_while(|&letter| part(letter) || letter == '.')
                    .map(char::len_utf8)
                    .sum();
                let (prefix, owner) = path.split_at(path.len() - owner_len);
                let named_as_the_device = owner == "device"
                    || owner.ends_with(".device")
                    || (owner == "self" && file.ends_with("mod.rs"));
                let by_method = [".lock(", ".try_lock(", ".get_mut(", ".into_inner("]
                    .iter()
                    .any(|method| after.starts_with(method));
                if prefix.ends_with("&mut*lock(&") {
                    Take::Setter
                } else if prefix.ends_with("&*lock(&") && after.starts_with(')')
                    || prefix.ends_with("lock(&")
                        && (after.starts_with(").clone()") || after.starts_with(").pairing()"))
                {
                    Take::Read
                } else if prefix.ends_with("lock(&") || by_method || named_as_the_device {
                    Take::Other
                } else {
                    continue;
                }
            } else {
                continue;
            };
            places.push(Place {
                file: file.clone(),
                take,
                function: enclosing(&code, at),
                form,
            });
        }
    }
    places
}

/// The device's memory of the host in use is made in one place, taken to be replaced in one place,
/// and every other take of it is a read that is counted here: a new take, in whatever form (the
/// helper, a method of the mutex, from a child module, through the device's own name) fails this case
/// until it is read and counted.
#[test]
fn the_memory_of_the_host_in_use_is_set_in_one_place_and_each_take_of_it_is_counted() {
    let places = memory_places();
    let of =
        |take: Take| -> Vec<&Place> { places.iter().filter(|place| place.take == take).collect() };
    let members = of(Take::Member);
    assert_eq!(
        members.len(),
        2,
        "the memory is a member of the device and is made once: {members:?}"
    );
    assert!(
        members.iter().all(|place| place.file == "device/mod.rs"),
        "the member and its construction stand in the device's own file: {members:?}"
    );
    let others = of(Take::Other);
    assert!(
        others.is_empty(),
        "a place takes the memory in a form that is neither the setter nor a counted read: {others:?}"
    );
    let setters = of(Take::Setter);
    assert_eq!(
        setters.len(),
        1,
        "one place takes the memory to replace it: {setters:?}"
    );
    assert!(
        setters[0]
            .form
            .contains("std::mem::replace(&mut*lock(&self.in_use)")
            && setters[0].file == "device/mod.rs"
            && setters[0].function == "publish",
        "the one setter is the replace in `publish`: {setters:?}"
    );
    let reads = of(Take::Read);
    assert_eq!(
        reads.len(),
        4,
        "the memory is read in four places (the view, the choice, its pairing and the pairing in use): {reads:?}"
    );
    assert!(
        reads.iter().all(|place| place.file == "device/mod.rs"),
        "every read stands in the device's own file: {reads:?}"
    );
}

/// A call of a function or a method, as the squeezed code says it.
#[derive(Debug)]
struct Call {
    /// The file, from the source folder.
    file: String,
    /// The function that the call stands in.
    function: String,
    /// The code before the name of the callee, as far as the path that names it.
    path: String,
    /// The code between the call's parentheses.
    arguments: String,
}

impl Call {
    /// The call as one piece of code.
    fn code(&self) -> String {
        format!("{}({})", self.path, self.arguments)
    }
}

/// The code between the parentheses that `after` opens with, to the one that closes them.
fn arguments_of(after: &str) -> String {
    let mut depth = 0_usize;
    let mut inside = String::new();
    for letter in after.chars() {
        match letter {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            break;
        }
        inside.push(letter);
    }
    inside.chars().skip(1).collect()
}

/// Each call of `name`, as a function or a method (named through a dot or a path), in the code under
/// the source folder's `folder`.
fn calls_of(name: &str, folder: &str) -> Vec<Call> {
    let mut calls = Vec::new();
    for (file, code) in code_under(folder) {
        for (at, _) in code.match_indices(name) {
            let before = &code[..at];
            let after = &code[at + name.len()..];
            if after.starts_with('(') && (before.ends_with('.') || before.ends_with("::")) {
                calls.push(Call {
                    file: file.clone(),
                    function: enclosing(&code, at),
                    path: format!("{}{name}", last_chars(before, 24)),
                    arguments: arguments_of(after),
                });
            }
        }
    }
    calls
}

/// The publisher has one caller, the settle step's own, and the step has one caller outside the
/// device: the application's settle under the choice gate. The scan finds a call that spells the name
/// after a dot or a path and opens a bracket at once, in the code under the folder it is given, and
/// for the step only the calls whose arguments name `holding`. It does not find a call through
/// another name (a function pointer, an alias or a re-export), or a call of the step whose
/// arguments do not name `holding`.
#[test]
fn the_settle_step_calls_the_publisher_once_and_one_function_calls_the_step() {
    let device = squeezed(&source("device/mod.rs"));
    assert_eq!(
        device.matches("fn publish(&self,now:InUse)->InUse").count(),
        1,
        "the publisher is one function with the signature it was given"
    );
    let publishes = calls_of("publish", "device");
    assert_eq!(
        publishes.len(),
        1,
        "one call of the publisher stands under the device's folder: {publishes:?}"
    );
    assert!(
        publishes[0]
            .code()
            .ends_with("self.publish(answer.memory.clone())")
            && publishes[0].file == "device/mod.rs"
            && publishes[0].function == "settle",
        "the one caller of the publisher is the settle step: {publishes:?}"
    );
    assert_eq!(
        device
            .matches("pub fn settle(&self,holding:Holding)->Settle")
            .count(),
        1,
        "the settle step is one public function with the signature it was given"
    );
    let steps = calls_of("settle", "");
    let (pure, others): (Vec<_>, Vec<_>) = steps
        .iter()
        .partition(|call| call.path.ends_with("settle::settle"));
    assert_eq!(
        pure.len(),
        1,
        "the pure rule is called once, by the device: {pure:?}"
    );
    assert!(
        pure[0].file == "device/mod.rs" && pure[0].function == "settle",
        "the pure rule is called by the settle step alone: {pure:?}"
    );
    let callers: Vec<_> = others
        .into_iter()
        .filter(|call| call.arguments.to_lowercase().contains("holding"))
        .collect();
    assert_eq!(
        callers.len(),
        1,
        "the settle step is called from one place: {callers:?}"
    );
    assert!(
        callers[0].file == "state.rs" && callers[0].function == "settle_under_the_gate",
        "the one caller of the settle step is the application's settle under the gate: {callers:?}"
    );
}

/// The older ways to take a host up are gone: a decision that is made from one event, from the newest
/// record or from the first listed host is the fault that the decision from the records replaced.
#[test]
fn the_older_ways_to_take_a_host_up_do_not_exist() {
    for needle in [
        "use_first_host",
        "newest_host",
        "hosts::resume(",
        "fn resume<",
    ] {
        let found = lines_with(needle);
        assert!(found.is_empty(), "{needle} stands again: {found:?}");
    }
}
