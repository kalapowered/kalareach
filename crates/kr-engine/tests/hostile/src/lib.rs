// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A plugin that does what no plugin should. The tests of the engine run it: each hook that they
//! send names one of its faults, and "ask" has it ask for whatever they like.

use kr_plugin_api::call::{Answer, Call};
use kr_plugin_api::{Event, Request, Start, Want, pack, unpack};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;

#[link(wasm_import_module = "kr")]
unsafe extern "C" {
    fn send(at: *const u8, length: usize);
    fn now() -> i64;
    fn log(level: u32, at: *const u8, length: usize);
}

thread_local! {
    /// The number of the last request.
    static LAST: Cell<u64> = const { Cell::new(0) };
    /// Requests that only tell the test something.
    static TOLD: RefCell<HashSet<u64>> = RefCell::default();
    /// The number of the last one that a test wanted.
    static WANTED: Cell<u64> = const { Cell::new(0) };
    static SPINS: Cell<bool> = const { Cell::new(false) };
    /// What it saved breaks it, but not before it has something to do.
    static SLOW_POISON: Cell<bool> = const { Cell::new(false) };
    static KEEPS: RefCell<Vec<Vec<u8>>> = RefCell::default();
}

#[unsafe(no_mangle)]
extern "C" fn kr_alloc(length: usize) -> *mut u8 {
    Box::into_raw(vec![0_u8; length].into_boxed_slice()).cast()
}

fn message(at: *mut u8, length: usize) -> Vec<u8> {
    // SAFETY: `kr_alloc` made it, and the host has filled it in.
    unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(at, length)) }.into_vec()
}

fn say(bytes: &[u8]) {
    // SAFETY: bytes of ours.
    unsafe { send(bytes.as_ptr(), bytes.len()) }
}

fn write(level: u32, line: &str) {
    // SAFETY: bytes of ours.
    unsafe { log(level, line.as_ptr(), line.len()) }
}

fn ask(want: Want, tail: &[u8]) -> u64 {
    let id = LAST.get() + 1;
    LAST.set(id);
    say(&pack(&Request { id, want }, tail).unwrap());
    id
}

/// Tells the test something: the host of the tests gets every `Written`.
fn tell(what: &str, tail: &[u8]) {
    let id = ask(Want::Written { start: what.to_owned() }, tail);
    TOLD.with_borrow_mut(|told| told.insert(id));
}

#[unsafe(no_mangle)]
extern "C" fn kr_start(at: *mut u8, length: usize) {
    std::panic::set_hook(Box::new(|why| write(0, &why.to_string())));
    let message = message(at, length);
    let (start, saved) = unpack::<Start>(&message).expect("a start");
    assert!(!saved.starts_with(b"poison"), "it can't read what it saved");
    SLOW_POISON.set(saved.starts_with(b"slow poison"));
    tell(&format!("start {}", start.host.version), saved);
}

#[unsafe(no_mangle)]
extern "C" fn kr_handle(at: *mut u8, length: usize) {
    let message = message(at, length);
    match unpack::<Event>(&message) {
        Some((Event::Hook(hook), tail)) => fault(&hook.name, tail),
        Some((Event::Reply { to, reply }, tail)) => {
            if SPINS.get() {
                ask(Want::Sleep { ms: 0 }, &[]);
            } else if !TOLD.with_borrow_mut(|told| told.remove(&to)) {
                tell(&format!("reply {to}"), &pack(&reply, tail).unwrap());
            }
        }
        Some((Event::Ended, _)) => {
            ask(Want::Write { name: "last".into() }, b"the last words");
            ask(Want::Sleep { ms: 300 }, &[]);
            tell("ended", &[]);
        }
        Some((Event::Screen(screen), _)) => {
            tell("screen", &pack(&screen, &[]).unwrap());
        }
        Some(_) => {}
        None => panic!("no event"),
    }
}

fn deep(down: u64) -> u64 {
    if down == 0 { 0 } else { std::hint::black_box(deep(down - 1)) + 1 }
}

fn fault(name: &str, tail: &[u8]) {
    assert!(!SLOW_POISON.get(), "it can't use what it saved");
    match name {
        "ask" => {
            let (want, tail) = unpack::<Want>(tail).expect("a want");
            WANTED.set(ask(want, tail));
        }
        "give-up" => {
            ask(Want::Cancel { id: WANTED.get() }, &[]);
        }
        "unknown" => {
            LAST.set(LAST.get() + 1);
            let header = format!("{{\"id\":{},\"want\":\"fly\",\"to\":7}}", LAST.get());
            say(&[&(header.len() as u32).to_le_bytes(), header.as_bytes()].concat());
        }
        "loop" => loop {
            std::hint::black_box(0);
        },
        "panic" => panic!("on purpose"),
        "deep" => tell("deep", &deep(u64::MAX).to_le_bytes()),
        "grow" => loop {
            KEEPS.with_borrow_mut(|keeps| keeps.push(vec![1; 1 << 20]));
        },
        "hold" => KEEPS.with_borrow_mut(|keeps| keeps.push(vec![1; 40 << 20])),
        "flood" => loop {
            ask(Want::Sleep { ms: 60_000 }, &[]);
        },
        "flood-bytes" => loop {
            ask(forget(""), &vec![0; 10 << 20]);
        },
        "flood-log" => (0..1000).for_each(|line| write(2, &format!("line {line}"))),
        // SAFETY: none. That the host looks is what is tested.
        "outside" => unsafe { send(usize::MAX as *const u8, 100) },
        "outside-length" => unsafe { send(16 as *const u8, usize::MAX) },
        "garbage" => say(b"\xff\xff\xff\x7fnot a request"),
        "twice" => {
            let one = pack(&Request { id: 7_000, want: Want::Sleep { ms: 60_000 } }, &[]).unwrap();
            say(&one);
            say(&one);
        }
        "spin" => {
            SPINS.set(true);
            ask(Want::Sleep { ms: 0 }, &[]);
        }
        // Work that takes long and ends.
        "work" => {
            let rounds = u64::from_le_bytes(tail.try_into().unwrap());
            let sum = (0..rounds).fold(0_u64, |sum, one| std::hint::black_box(sum ^ one));
            tell("worked", &sum.to_le_bytes());
        }
        // SAFETY: the host's own clock.
        "clock" => tell("clock", &unsafe { now() }.to_le_bytes()),
        "saved" => tell("saved", tail),
        other => panic!("no fault with the name {other}"),
    }
}

#[unsafe(no_mangle)]
extern "C" fn kr_call(at: *mut u8, length: usize) -> u64 {
    let message = message(at, length);
    let (call, tail) = unpack::<Call>(&message).expect("a call");
    let answer = match call {
        Call::Quote { shell, word } => match shell.as_str() {
            "loop" => loop {
                std::hint::black_box(0);
            },
            "panic" => panic!("on purpose"),
            "send" => {
                tell("no", &[]);
                Answer::Unknown
            }
            // SAFETY: the host's own clock.
            "clock" => Answer::Text { text: unsafe { now() }.to_string() },
            _ => Answer::Text { text: format!("'{word}' {}", tail.len()) },
        },
        _ => Answer::Unknown,
    };
    let answer = pack(&answer, &[]).unwrap().leak();
    ((answer.as_ptr() as u64) << 32) | answer.len() as u64
}

/// A request that anything can stand for.
fn forget(item: &str) -> Want {
    Want::Forget { item: item.to_owned(), text: String::new(), bad: false }
}
