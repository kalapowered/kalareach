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

/// The device's memory of the host in use has one setter, the settle step's own, and one caller of
/// it: every other line that takes the memory only reads it.
#[test]
fn the_memory_of_the_host_in_use_has_one_setter_and_one_caller() {
    let takes = lines_with("lock(&self.in_use)");
    let setters: Vec<_> = takes
        .iter()
        .filter(|(_, line)| {
            !line.contains("&*lock(&self.in_use)") && !line.contains("lock(&self.in_use).pairing()")
        })
        .collect();
    assert_eq!(
        setters.len(),
        1,
        "a line other than a read takes the memory: {setters:?}"
    );
    assert!(
        setters[0]
            .1
            .contains("std::mem::replace(&mut *lock(&self.in_use), now.clone())"),
        "the one setter is the replace in `publish`: {setters:?}"
    );
    let device = source("device/mod.rs");
    let at = device
        .find("std::mem::replace(&mut *lock(&self.in_use)")
        .expect("the setter is in the device");
    let signature = device[..at]
        .rfind("\n    fn ")
        .map(|start| &device[start..at])
        .expect("the setter is in a function");
    assert!(
        signature.contains("fn publish(&self, now: InUse)"),
        "the setter is the function `publish`: {signature}"
    );
    let callers = lines_with("self.publish(answer.");
    assert_eq!(
        callers.len(),
        1,
        "the settle step is the one caller of the setter: {callers:?}"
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
