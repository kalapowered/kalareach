// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a phone sends to a session that has just started, in the login shell of the account.

#![cfg(unix)]

// Other tests use the rest of it.
#[allow(dead_code)]
mod machine;
mod scripts;

use machine::{Machine, SOON, read, write};
use scripts::script;
use serde_json::{Value, json};
use std::path::Path;
use std::time::{Duration, Instant};

/// Has the start file of each shell do this. `ours`: behind the lines of `kr setup`, with which the
/// shell says when it is at its prompt.
fn start_files(home: &Path, ours: bool, sh: &str, fish: &str) {
    let root = home.join(".kalareach");
    std::fs::create_dir_all(home.join(".config/fish/conf.d")).unwrap();
    // fish 3 would have Python read all manual pages at its first start where this is missing.
    std::fs::create_dir_all(home.join(".local/share/fish/generated_completions")).unwrap();
    std::fs::create_dir_all(root.join("bin")).unwrap();
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_kr"), root.join("bin/kr")).unwrap();
    for (shell, file, before, after) in [
        ("zsh", ".zshrc", "PROMPT='$ '\n", sh),
        ("bash", ".bashrc", "PS1='$ '\n", sh),
        ("fish", ".config/fish/conf.d/kalareach.fish", "set fish_greeting\n", ""),
    ] {
        let marks = script(shell, &format!("marks.{shell}"))
            .replace("{root}", &format!("'{}'", root.display()))
            .replace("{kr}", &format!("'{}/bin/kr'", root.display()))
            .replace("{hides}", "");
        let at = home.join(format!("marks.{shell}"));
        std::fs::write(&at, marks).unwrap();
        let lines = format!("# >>> KalaReach: ours\nsource '{}'\n# <<< KalaReach\n", at.display());
        let lines = if ours { lines } else { String::new() };
        std::fs::write(home.join(file), format!("{before}{lines}{after}")).unwrap();
    }
    std::fs::write(home.join(".bash_profile"), "source ~/.bashrc\n").unwrap();
    std::fs::write(home.join(".config/fish/config.fish"), fish).unwrap();
}

fn call(machine: &Machine, call: &Value, key: &str) -> Value {
    let mut socket = machine.socket();
    write(&mut socket, &json!({ "to": "call", "call": call, "key": key }));
    loop {
        let mut answer = read(&mut socket).expect("an answer");
        if answer["got"].is_object() {
            return answer["got"].take();
        }
    }
}

fn start(machine: &Machine, folder: &Path) -> String {
    std::fs::create_dir_all(folder).unwrap();
    let start = json!({ "do": "start", "folder": folder, "window": false });
    let got = call(machine, &start, &folder.to_string_lossy());
    got["session"].as_str().unwrap_or_else(|| panic!("{got}")).to_owned()
}

/// The number of what is in front, as a phone that looks now has it.
fn front(machine: &Machine, id: &str) -> Value {
    let sessions = machine.status()["sessions"].take();
    let mut sessions = sessions.as_array().unwrap().iter().map(|one| &one["session"]);
    sessions.find(|one| one["id"] == id).expect("the session")["front"].clone()
}

/// Sends a line. The words of the refusal, if it isn't taken.
fn say(machine: &Machine, id: &str, front: &Value, text: &str) -> Option<String> {
    send(machine, id, front, json!({ "do": "say", "text": text, "when": "queue" }))
}

fn send(machine: &Machine, id: &str, front: &Value, mut act: Value) -> Option<String> {
    (act["session"], act["front"]) = (id.into(), front.clone());
    let got = call(machine, &act, &format!("{id} {act}"));
    got["failure"]["text"].as_str().map(str::to_owned)
}

/// Somebody starts a session and types at once. Whatever the shell has come to when the lines
/// arrive, they were written for its first prompt: each of them runs once, in its order, and none
/// is refused.
#[test]
fn lines_of_the_first_moments_run_once() {
    for ours in [true, false] {
        let mut machine = Machine::start();
        let sh = "uname\ncase $PWD in */slow) sleep 1 ;; esac\necho ready\nsleep 0.2\n";
        let fish = "uname\nstring match -q '*/slow' $PWD; and sleep 1\necho ready\nsleep 0.2\n";
        start_files(&machine.home, ours, sh, fish);
        let one = |machine: &Machine, number: u64| {
            // From before the start file has run its first program to well after the prompt.
            let (kind, after) = match number.is_multiple_of(2) {
                true => ("slow", number * 100),
                false => ("quick", number * 50),
            };
            let folder = machine.home.join(format!("{number}/{kind}"));
            let id = start(machine, &folder);
            let mut known = front(machine, &id);
            std::thread::sleep(Duration::from_millis(after));
            let mut said = Vec::new();
            for line in ["one", "two"] {
                let text = format!("echo {line} >>ran");
                // In every third session a button types the first one.
                said.push(match line == "one" && number.is_multiple_of(3) {
                    true => {
                        let tap = json!({ "do": "run", "command": "shell/history", "value": text });
                        send(machine, &id, &known, tap)
                    }
                    false => say(machine, &id, &known, &text),
                });
                known = front(machine, &id);
            }
            let ran = || std::fs::read_to_string(folder.join("ran")).unwrap_or_default();
            let since = Instant::now();
            let taken = said.iter().filter(|refusal| refusal.is_none()).count();
            while ran().lines().count() < taken && since.elapsed() < SOON {
                std::thread::sleep(Duration::from_millis(50));
            }
            // One that runs twice needs a moment for that.
            std::thread::sleep(Duration::from_millis(1500));
            (id, format!("{kind} after {after} ms"), said, ran())
        };
        let sessions: Vec<_> = std::thread::scope(|scope| {
            let (one, machine) = (&one, &machine);
            let all: Vec<_> =
                (0..24).map(|number| scope.spawn(move || one(machine, number))).collect();
            all.into_iter().map(|one| one.join().unwrap()).collect()
        });
        let (mut counts, mut wrong) = ([0; 5], Vec::new());
        for (id, what, said, ran) in sessions {
            machine.sessions.push(id);
            let times = ["one", "two"].map(|line| ran.lines().filter(|ran| *ran == line).count());
            let run = times.iter().filter(|times| **times > 0).count();
            let twice = times.iter().filter(|times| **times > 1).count();
            let refused = said.iter().flatten().count();
            let lost = said.len() - refused - run;
            for (count, more) in counts.iter_mut().zip([said.len(), run, refused, twice, lost]) {
                *count += more;
            }
            if ran != "one\ntwo\n" {
                wrong.push(format!("{what}: refused {said:?}, ran {ran:?}"));
            }
        }
        let [sent, run, refused, twice, lost] = counts;
        println!("{sent} sent, {run} run, {refused} refused, {twice} run twice, {lost} lost");
        assert!(wrong.is_empty(), "with our lines: {ours}, {counts:?}: {wrong:#?}");
    }
}

fn wait(what: &str, until: &dyn Fn() -> bool) {
    let since = Instant::now();
    while !until() {
        assert!(since.elapsed() < SOON, "waited too long for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn file(at: &Path) -> String {
    std::fs::read_to_string(at).unwrap_or_default()
}

fn press(machine: &Machine, id: &str, key: &str) {
    let press = json!({ "do": "press", "keys": [key] });
    assert_eq!(send(machine, id, &front(machine, id), press), None);
}

/// The start file asks something and goes on by itself. An answer to that which comes only now is no
/// command, whether the question had its card by then or not.
#[test]
fn an_answer_that_comes_after_the_start_file_is_refused() {
    for (asks, seconds) in [("Would you like to update? [Y/n]", 5), ("Your name:", 4)] {
        let mut machine = Machine::start();
        let asks = format!(
            "bash -c 'printf \"{asks} \"; touch ~/asked; read -r -t {seconds} told'\ntouch ~/over\n"
        );
        start_files(&machine.home, true, &asks, &asks);
        let folder = machine.home.join("work");
        let id = start(&machine, &folder);
        machine.sessions.push(id.clone());
        wait("the question", &|| machine.home.join("asked").exists());
        // For as long as a person takes to read it.
        std::thread::sleep(Duration::from_secs(2));
        let known = front(&machine, &id);
        wait("the start file's end", &|| machine.home.join("over").exists());
        std::thread::sleep(Duration::from_secs(1));
        let now = front(&machine, &id);
        // Only zsh puts what its start file runs in front, and only that has a number of its own.
        if now == known {
            return;
        }
        let refusal = say(&machine, &id, &known, "touch answered");
        assert!(
            refusal.as_ref().is_some_and(|why| why.starts_with("The program changed")),
            "{asks}: {refusal:?}"
        );
        assert_eq!(say(&machine, &id, &now, "touch command"), None);
        wait("the command", &|| folder.join("command").exists());
        assert!(!folder.join("answered").exists(), "{asks}");
    }
}

/// A program of the start file takes the keyboard for good and says no more. What a person sends
/// then is for that program.
#[test]
fn a_program_that_the_start_file_ends_in_gets_the_line() {
    let mut machine = Machine::start();
    let ends = "sh -c 'echo ready; stty raw; exec cat >~/got'\n";
    start_files(&machine.home, true, ends, ends);
    let id = start(&machine, &machine.home.join("work"));
    machine.sessions.push(id.clone());
    let before = front(&machine, &id);
    wait("the program", &|| machine.home.join("got").exists());
    // Until it is known that no prompt comes.
    std::thread::sleep(Duration::from_secs(8));
    let now = front(&machine, &id);
    // As above. Without a group of its own it looks as the shell's own editor does, and the person
    // is told to look.
    if now == before {
        return;
    }
    assert_eq!(say(&machine, &id, &now, "hello"), None);
    wait("the line", &|| file(&machine.home.join("got")).starts_with("hello"));
}

/// Two phones: what one of them sent for the first prompt is not for the program that reads what the
/// other one says.
#[test]
fn a_line_for_the_prompt_goes_to_no_program() {
    let mut machine = Machine::start();
    let runs = "echo one\nsleep 1\necho two\ntouch ~/over\n";
    start_files(&machine.home, true, runs, runs);
    let folder = machine.home.join("work");
    let id = start(&machine, &folder);
    machine.sessions.push(id.clone());
    let before = front(&machine, &id);
    wait("the start file's end", &|| machine.home.join("over").exists());
    std::thread::sleep(Duration::from_millis(500));
    let now = front(&machine, &id);
    // As above. Elsewhere the prompt has the number that the command begins with, and what is sent
    // with that one is for the command.
    if now == before {
        return;
    }
    assert_eq!(say(&machine, &id, &now, "cat >got"), None);
    wait("cat", &|| folder.join("got").exists());
    assert_eq!(say(&machine, &id, &front(&machine, &id), "data"), None);
    // On a computer that is busy it may come too late, which is said.
    let refusal = say(&machine, &id, &before, "touch there");
    wait("the data", &|| !file(&folder.join("got")).is_empty());
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(file(&folder.join("got")), "data\n", "{refusal:?}");
    if refusal.is_none() {
        press(&machine, &id, "ctrl+d");
        wait("the line at the prompt", &|| folder.join("there").exists());
    }
}

/// What was sent to a program comes long after that has ended. A command that began right behind it
/// doesn't make it one for the shell.
#[test]
fn a_line_for_a_program_that_is_long_over_is_refused() {
    let mut machine = Machine::start();
    start_files(&machine.home, true, "", "");
    let folder = machine.home.join("work");
    let id = start(&machine, &folder);
    machine.sessions.push(id.clone());
    let before = front(&machine, &id);
    assert_eq!(say(&machine, &id, &before, "cat >got"), None);
    wait("cat", &|| folder.join("got").exists() && front(&machine, &id) != before);
    let cat = front(&machine, &id);
    press(&machine, &id, "ctrl+c");
    wait("the next command", &|| {
        say(&machine, &id, &front(&machine, &id), "sleep 5; touch over").is_none()
    });
    std::thread::sleep(Duration::from_secs(3));
    let refusal = say(&machine, &id, &cat, "touch late");
    assert!(
        refusal.as_ref().is_some_and(|why| why.starts_with("The program changed")),
        "{refusal:?}"
    );
    wait("its end", &|| folder.join("over").exists());
    std::thread::sleep(Duration::from_secs(1));
    assert!(!folder.join("late").exists());
}
