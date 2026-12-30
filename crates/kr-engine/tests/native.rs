// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A plugin that is linked in runs in the same way as a module: the same messages, the same new
//! start after a panic.

mod support;

use kr_engine::api::call::{Answer, Call};
use kr_engine::api::{Event, Request, Start, Want, pack, unpack};
use kr_engine::{Code, Level, Native, Wrong};
use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use support::{Heard, Plugin, folder, limits, may};

thread_local! {
    /// As a real one has its state: there is one instance on a thread.
    static LIVES: Cell<u32> = const { Cell::new(0) };
}

struct Small;

impl Drop for Small {
    fn drop(&mut self) {
        LIVES.set(LIVES.get() - 1);
    }
}

fn told(id: u64, what: String, tail: &[u8]) -> Vec<Vec<u8>> {
    vec![pack(&Request { id, want: Want::Written { start: what } }, tail).unwrap()]
}

impl Native for Small {
    fn start(&mut self, message: &[u8]) -> Vec<Vec<u8>> {
        let (start, saved) = unpack::<Start>(message).unwrap();
        assert_eq!(LIVES.get(), 1);
        told(1, format!("start {}", start.host.version), saved)
    }

    fn handle(&mut self, message: &[u8]) -> Vec<Vec<u8>> {
        let (event, tail) = unpack::<Event>(message).unwrap();
        match event {
            Event::Hook(hook) if hook.name == "panic" => panic!("on purpose"),
            Event::Hook(hook) => told(2, hook.name, tail),
            Event::Ended => told(3, "ended".to_owned(), &[]),
            _ => Vec::new(),
        }
    }

    fn logged(&mut self) -> Vec<(Level, String)> {
        vec![(Level::Info, "a line".to_owned())]
    }
}

/// It asks for two things under the same number, or takes the first one back before.
struct Twice(bool);

impl Native for Twice {
    fn start(&mut self, _: &[u8]) -> Vec<Vec<u8>> {
        let back = pack(&Request { id: 2, want: Want::Cancel { id: 1 } }, &[]).unwrap();
        let back = if self.0 { vec![back] } else { Vec::new() };
        [told(1, "one".into(), &[]), back, told(1, "two".into(), &[])].concat()
    }

    fn handle(&mut self, _: &[u8]) -> Vec<Vec<u8>> {
        Vec::new()
    }

    fn logged(&mut self) -> Vec<(Level, String)> {
        Vec::new()
    }
}

/// The first look at a plugin finds what would end it in its first moment.
#[test]
fn a_number_that_is_used_twice_is_found_before_it_runs() {
    let starts = |back| {
        let code = Code::native(move || Box::new(Twice(back)), |_| Vec::new());
        code.starts(&support::start(1), &limits()).map(|wants| wants.len())
    };
    assert_eq!(starts(false), Err(Wrong::Broke("it used a number twice".into())));
    assert_eq!(starts(true), Ok(3));
}

#[test]
fn one_that_is_linked_in_runs_like_a_module() {
    let make = || -> Box<dyn Native> {
        LIVES.set(LIVES.get() + 1);
        Box::new(Small)
    };
    let answer = |message: &[u8]| {
        let (_, tail) = unpack::<Call>(message).unwrap();
        pack(&Answer::Text { text: tail.len().to_string() }, &[]).unwrap()
    };
    let code = Arc::new(Code::native(make, answer));
    let call = Call::Quote { shell: "sh".into(), word: "a".into() };
    assert_eq!(code.ask(&call, b"123"), Ok(Answer::Text { text: "3".into() }));

    let folder = folder("native");
    let may = may(&folder);
    let mut plugin = Plugin::of("native", code, limits(), may, Arc::default(), folder);
    plugin.fault("saved", b"x");
    assert_eq!(plugin.told("saved"), b"x");
    plugin.hear("a line of its log", |heard| match heard {
        Heard::Log(Level::Info, line) => (line == "a line").then_some(()),
        _ => None,
    });
    plugin.fault("panic", &[]);
    assert_eq!(plugin.down().why, Some(Wrong::Broke("on purpose".into())));
    plugin.told("start 2");
    plugin.instance.as_ref().unwrap().renew();
    assert_eq!(plugin.down().why, None);
    plugin.told("start 3");
    plugin.instance.take().unwrap().end();
    plugin.told("ended");
    assert!(!plugin.down().again);
}

/// It sleeps, and goes on to sleep whatever wakes it. It counts how often it did.
struct Sleeper(Arc<AtomicU64>);

impl Sleeper {
    fn sleeps(&self) -> Vec<u8> {
        let id = 10 + self.0.fetch_add(1, Ordering::Relaxed);
        pack(&Request { id, want: Want::Sleep { ms: 60_000 } }, &[]).unwrap()
    }
}

impl Native for Sleeper {
    fn start(&mut self, _: &[u8]) -> Vec<Vec<u8>> {
        [told(1, "start 1".into(), &[]), vec![self.sleeps()]].concat()
    }

    fn handle(&mut self, message: &[u8]) -> Vec<Vec<u8>> {
        match unpack::<Event>(message).unwrap().0 {
            Event::Reply { to: 10.., .. } => vec![self.sleeps()],
            _ => Vec::new(),
        }
    }

    fn logged(&mut self) -> Vec<(Level, String)> {
        Vec::new()
    }
}

/// The last thing that ends in `kr` is what does the work, and the plugins run until then.
#[test]
fn one_that_sleeps_is_left_asleep_when_everything_ends() {
    let slept = Arc::new(AtomicU64::new(0));
    let of = slept.clone();
    let code = Code::native(move || Box::new(Sleeper(of.clone())), |_| Vec::new());
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let folder = folder("asleep");
    let may = may(&folder);
    let on = runtime.handle().clone();
    let plugin = Plugin::on(on, "asleep", Arc::new(code), limits(), may, Arc::default(), folder);
    plugin.told("start 1");
    runtime.shutdown_timeout(Duration::from_secs(5));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(slept.load(Ordering::Relaxed), 1);
}
