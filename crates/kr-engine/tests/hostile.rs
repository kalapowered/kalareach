// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a plugin can do wrong, and that each time only the plugin ends.

mod support;

use kr_engine::api::call::{Answer, Call};
use kr_engine::api::{Error, Event, Reply, Row, Screen, Want, Wish, unpack};
use kr_engine::{Asked, Code, Down, Level, Limits, Wrong};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};
use support::{Heard, Kept, Plugin, code, folder, limits, may, module};

/// Has it do this, and gives the reason why it was ended. It has to be back after that.
fn ends(name: &str, fault: &str) -> Wrong {
    let plugin = Plugin::start(name, limits());
    plugin.fault(fault, &[]);
    let down = plugin.down();
    assert!(down.again, "{down:?}");
    plugin.told("start 2");
    plugin.fault("saved", b"it works");
    assert_eq!(plugin.told("saved"), b"it works");
    down.why.unwrap()
}

#[test]
fn an_endless_loop_ends() {
    assert_eq!(ends("loop", "loop"), Wrong::Work);
}

#[test]
fn a_panic_says_what_it_was() {
    let Wrong::Broke(words) = ends("panic", "panic") else { panic!() };
    assert!(words.contains("on purpose"), "{words}");
}

#[test]
fn a_call_without_an_end_and_places_outside_its_memory_end_it() {
    assert!(matches!(ends("deep", "deep"), Wrong::Broke(_)));
    assert!(matches!(ends("outside", "outside"), Wrong::Broke(_)));
    assert!(matches!(ends("outside-length", "outside-length"), Wrong::Broke(_)));
}

#[test]
fn a_long_message_may_be_more_work() {
    // The JSON of a hook that holds a whole file. The limit for a short one is reached by a part.
    let plugin = Plugin::start("long", Limits { work: 10_000_000, ..limits() });
    let value = "a line of a file with \"quotes\"\n".repeat(4 << 15);
    let want = Want::Links { text: value.clone() };
    plugin.ask(want, &[]);
    plugin.hear("the request", |heard| match heard {
        Heard::Want(_, want, _) => {
            assert!(matches!(&**want, Want::Links { text } if *text == value));
            Some(())
        }
        Heard::Down(down) => panic!("{down:?}"),
        _ => None,
    });
}

#[test]
fn it_gets_no_more_memory_than_it_may_have() {
    assert_eq!(ends("grow", "grow"), Wrong::Memory);
}

#[test]
fn a_flood_ends_it() {
    assert_eq!(ends("flood", "flood"), Wrong::Flood);
    assert_eq!(ends("flood-bytes", "flood-bytes"), Wrong::Flood);
}

#[test]
fn a_burst_waits_until_the_host_has_answered() {
    let plugin = Plugin::start("burst", limits());
    for number in 0..3_000 {
        plugin.ask(forget(&number.to_string()), &[]);
    }
    let most = limits().open / 2;
    for number in 0..3_000 {
        if number > 0 && number % most == 0 {
            // The rest waits for this.
            assert!(!plugin.wants(Duration::from_millis(200)));
            let asked = std::mem::take(&mut *plugin.kept.asked.lock().unwrap());
            assert_eq!(asked.len(), most);
            asked.into_iter().for_each(Asked::done);
        }
        let item = plugin.hear("the next", |heard| match heard {
            Heard::Want(_, want, _) => match &**want {
                Want::Forget { item, .. } => Some(item.clone()),
                other => panic!("{other:?}"),
            },
            Heard::Down(down) => panic!("{down:?}"),
            _ => None,
        });
        assert_eq!(item, number.to_string());
    }
}

#[test]
fn a_burst_that_nobody_answers_ends_it() {
    let limits = Limits { answer: Duration::from_millis(50), ..limits() };
    let plugin = Plugin::start("burst-alone", limits);
    for number in 0..2_000 {
        plugin.ask(forget(&number.to_string()), &[]);
    }
    assert_eq!(plugin.down().why, Some(Wrong::Flood));
}

#[test]
fn much_that_the_host_still_holds_makes_room_before_more_comes() {
    let plugin = Plugin::start("burst-bytes", limits());
    let ask = |times| (0..times).for_each(|_| plugin.ask(forget("a"), &vec![0; 8 << 20]));
    let wants = |times| (0..times).all(|_| plugin.wants(Duration::from_secs(60)));
    let answer = || plugin.kept.asked.lock().unwrap().drain(..).for_each(Asked::done);
    ask(4);
    assert!(wants(4));
    // All nine at the same time would be more than may be on its way.
    ask(5);
    assert!(!plugin.wants(Duration::from_millis(200)));
    answer();
    assert!(wants(4));
    assert!(!plugin.wants(Duration::from_millis(200)));
    answer();
    assert!(wants(1));
}

#[test]
fn one_that_is_told_too_much_at_once_hears_nothing_of_it_and_lives_on() {
    let plugin = Plugin::start("long-event", limits());
    assert!(!plugin.told_fault("saved", &vec![0; limits().memory / 4 + 1]));
    plugin.fault("saved", b"short");
    assert_eq!(plugin.told("saved"), b"short");
}

#[test]
fn what_is_no_request_or_has_a_number_twice_ends_it() {
    assert!(matches!(ends("garbage", "garbage"), Wrong::Broke(_)));
    assert!(matches!(ends("twice", "twice"), Wrong::Broke(_)));
}

#[test]
fn its_log_has_a_limit() {
    let plugin = Plugin::start("log", limits());
    plugin.fault("flood-log", &[]);
    plugin.fault("flood-log", &[]);
    plugin.fault("saved", b"");
    let mut lines = 0;
    let last = plugin.hear("the last line", |heard| match heard {
        Heard::Log(Level::Warn, line) => Some(line.clone()),
        _ => None,
    });
    assert!(last.contains("left out"), "{last}");
    plugin.hear("the end of it", |heard| {
        lines += usize::from(matches!(heard, Heard::Log(..)));
        matches!(heard, Heard::Told(..)).then_some(())
    });
    assert_eq!(lines, 0);
}

#[test]
fn one_that_goes_wrong_too_often_stays_down() {
    let plugin = Plugin::start("often", limits());
    for again in [true, true, true, false] {
        plugin.fault("panic", &[]);
        assert_eq!(plugin.down().again, again);
        if again {
            plugin.hear("another start", |heard| matches!(heard, Heard::Told(..)).then_some(()));
        }
    }
}

#[test]
fn one_that_has_gone_well_may_go_wrong_as_often_as_before() {
    let plugin = Plugin::start("well", Limits { well: Duration::from_millis(300), ..limits() });
    let starts = || plugin.hear("a start", |heard| matches!(heard, Heard::Told(..)).then_some(()));
    for _ in 0..3 {
        plugin.fault("panic", &[]);
        assert!(plugin.down().again);
        starts();
    }
    std::thread::sleep(Duration::from_millis(400));
    plugin.instance.as_ref().unwrap().renew();
    starts();
    plugin.fault("panic", &[]);
    let again = plugin.hear("its end", |heard| match heard {
        Heard::Down(Down { why: Some(_), again }) => Some(*again),
        _ => None,
    });
    assert!(again);
}

#[test]
fn one_that_is_down_when_its_program_ends_comes_back_for_that_at_once() {
    const AGAIN: [Duration; 1] = [Duration::from_secs(60)];
    let mut plugin = Plugin::start("down-end", Limits { again: &AGAIN, ..limits() });
    plugin.fault("panic", &[]);
    assert!(plugin.down().again);
    let since = Instant::now();
    plugin.instance.take().unwrap().end();
    plugin.told("start 2");
    plugin.told("ended");
    assert!(!plugin.down().again);
    assert!(since.elapsed() < Duration::from_secs(30));
}

#[test]
fn one_that_goes_wrong_while_its_program_ends_comes_back_for_that() {
    let mut plugin = Plugin::start("wrong-end", limits());
    plugin.fault("work", &200_000_000_u64.to_le_bytes());
    plugin.fault("panic", &[]);
    plugin.instance.take().unwrap().end();
    assert!(plugin.down().again);
    plugin.told("start 2");
    plugin.told("ended");
    assert_eq!(plugin.down(), Down { why: None, again: false });
}

#[test]
fn what_goes_wrong_after_the_end_of_its_program_is_noted_and_no_more() {
    let mut plugin = Plugin::start("wrong-after", limits());
    plugin.fault("hold", &[]);
    plugin.ask(forget("a"), &[]);
    plugin.hear("the request", |heard| matches!(heard, Heard::Want(..)).then_some(()));
    plugin.instance.take().unwrap().end();
    plugin.told("ended");
    // More than it has room for beside what it holds.
    let asked = plugin.kept.asked.lock().unwrap().pop().unwrap();
    asked.reply(Reply::Yes, vec![0; limits().memory / 4]);
    let line = plugin.hear("a line in the log", |heard| match heard {
        Heard::Log(Level::Error, line) => Some(line.clone()),
        _ => None,
    });
    assert!(line.contains("after the end of its process"), "{line}");
    // Nothing is held against it: it went wrong once.
    assert_eq!(plugin.down(), Down { why: None, again: false });
}

#[test]
fn one_that_waits_for_much_still_hears_of_the_end_of_its_program() {
    let limits = Limits { open: 40, answer: Duration::from_secs(60), ..limits() };
    let mut plugin = Plugin::start("busy-end", limits);
    (0..25).for_each(|_| plugin.ask(Want::Sleep { ms: 600_000 }, &[]));
    plugin.fault("saved", b"before");
    plugin.instance.take().unwrap().end();
    plugin.told("saved");
    plugin.told("ended");
    assert_eq!(plugin.down(), Down { why: None, again: false });
}

#[test]
fn one_that_never_rests_ends_soon_after_its_program() {
    let mut plugin = Plugin::start("spin-end", limits());
    plugin.fault("spin", &[]);
    let since = Instant::now();
    plugin.instance.take().unwrap().end();
    assert!(plugin.down().why.is_none());
    assert!((4..30).contains(&since.elapsed().as_secs()), "{:?}", since.elapsed());
}

#[test]
fn what_it_is_told_before_its_first_start_comes_to_it() {
    let (kept, folder) = (Arc::<Kept>::default(), folder("early"));
    let start = kept.saved.lock().unwrap();
    let plugin = Plugin::early("early", code(), limits(), may(&folder), kept.clone(), folder);
    plugin.fault("saved", b"early");
    drop(start);
    plugin.told("start 1");
    assert_eq!(plugin.told("saved"), b"early");
}

#[test]
fn more_than_it_can_take_before_its_start_is_told_to_the_host() {
    let (kept, folder) = (Arc::<Kept>::default(), folder("early-much"));
    let start = kept.saved.lock().unwrap();
    let plugin = Plugin::early("much", code(), limits(), may(&folder), kept.clone(), folder);
    // Too much before the host is even asked costs it no life.
    while kept.starts.load(Relaxed) == 0 {
        std::thread::sleep(Duration::from_millis(1));
    }
    for _ in 0..80 {
        plugin.fault("saved", &vec![0; 1 << 20]);
    }
    drop(start);
    assert_eq!(plugin.down().why, Some(Wrong::Behind));
    plugin.told("start 2");
}

#[test]
fn what_it_is_told_while_it_is_down_comes_to_its_next_life() {
    let plugin = Plugin::start("down", limits());
    // This breaks it only after a while, so that what comes next comes before its end.
    plugin.fault("loop", &[]);
    plugin.fault("saved", b"forgotten");
    plugin.down();
    plugin.fault("saved", b"kept");
    plugin.told("start 2");
    assert_eq!(plugin.told("saved"), b"kept");
}

#[test]
fn what_it_saved_comes_back_unless_that_is_what_breaks_it() {
    let plugin = Plugin::start("saved", limits());
    *plugin.kept.saved.lock().unwrap() = b"what it knew".to_vec();
    plugin.fault("panic", &[]);
    assert_eq!(plugin.told("start 2"), b"what it knew");
    *plugin.kept.saved.lock().unwrap() = b"poison".to_vec();
    plugin.fault("panic", &[]);
    assert!(plugin.down().again);
    assert!(plugin.down().again, "it fails with that");
    assert_eq!(plugin.told("start 4"), b"", "and starts without it");
}

#[test]
fn what_it_saved_goes_too_if_it_breaks_three_times_after_its_start() {
    let plugin = Plugin::start("saved-late", limits());
    *plugin.kept.saved.lock().unwrap() = b"slow poison".to_vec();
    plugin.fault("panic", &[]);
    assert_eq!(plugin.told("start 2"), b"slow poison");
    plugin.fault("saved", b"");
    assert_eq!(plugin.told("start 3"), b"slow poison", "twice may have other reasons");
    plugin.fault("saved", b"");
    assert_eq!(plugin.told("start 4"), b"");
    plugin.fault("saved", b"well again");
    assert_eq!(plugin.told("saved"), b"well again");
}

#[test]
fn one_that_never_rests_is_slowed_down_and_still_answers() {
    let plugin = Plugin::start("spin", Limits { steady: 1_000_000, ..limits() });
    let rounds = || {
        plugin.ask(forget(""), &[]);
        plugin.hear("the request", |heard| match heard {
            Heard::Want(id, ..) => Some(*id),
            _ => None,
        })
    };
    plugin.fault("spin", &[]);
    // What it may do at once is soon used up.
    std::thread::sleep(Duration::from_secs(2));
    let before = rounds();
    std::thread::sleep(Duration::from_secs(2));
    let done = rounds() - before;
    // The second look is one of them.
    assert!((2..1000).contains(&done), "{done} rounds in two seconds");
}

#[test]
fn one_that_doesnt_keep_up_ends() {
    let plugin = Plugin::start("behind", Limits { work: u64::MAX / 2, ..limits() });
    plugin.fault("work", &400_000_000_u64.to_le_bytes());
    for _ in 0..80 {
        plugin.fault("saved", &vec![0; 1 << 20]);
    }
    assert_eq!(plugin.down().why, Some(Wrong::Behind));
    plugin.told("start 2");
    plugin.fault("saved", b"new");
    // What came before it ended is forgotten.
    let mut old = 0;
    while plugin.told("saved") != b"new" {
        old += 1;
    }
    assert!(old < 40, "{old}");
}

#[test]
fn a_loop_ends_at_once_when_nobody_wants_it_any_more() {
    let mut plugin = Plugin::start("dropped", Limits { work: u64::MAX / 2, ..limits() });
    plugin.fault("loop", &[]);
    std::thread::sleep(Duration::from_millis(300));
    let kept = Arc::downgrade(&plugin.kept);
    plugin.kept = Arc::new(Kept::default());
    drop(plugin.instance.take());
    let since = Instant::now();
    while kept.upgrade().is_some() {
        assert!(since.elapsed() < Duration::from_secs(5), "its thread still runs");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn many_that_loop_dont_hold_up_a_good_one() {
    let loops: Vec<Plugin> = (0..4)
        .map(|n| Plugin::start(&format!("loops-{n}"), Limits { work: u64::MAX / 2, ..limits() }))
        .collect();
    loops.iter().for_each(|plugin| plugin.fault("loop", &[]));
    let good = Plugin::start("good", limits());
    let since = Instant::now();
    for _ in 0..100 {
        assert!(matches!(good.get(Want::Sleep { ms: 1 }, &[]), (Reply::Done, _)));
    }
    assert!(since.elapsed() < Duration::from_secs(5), "{:?}", since.elapsed());
}

#[test]
fn an_answer_for_a_life_before_goes_nowhere() {
    let plugin = Plugin::start("late", limits());
    plugin.ask(forget("a"), &[]);
    plugin.hear("the request", |heard| matches!(heard, Heard::Want(..)).then_some(()));
    let old = plugin.kept.asked.lock().unwrap().pop().unwrap();
    plugin.fault("panic", &[]);
    plugin.told("start 2");
    plugin.ask(forget("b"), &[]);
    plugin.hear("the request", |heard| matches!(heard, Heard::Want(..)).then_some(()));
    let new = plugin.kept.asked.lock().unwrap().pop().unwrap();
    assert_eq!(old.id(), new.id(), "both have the same number");
    old.reply(Reply::Yes, Vec::new());
    new.reply(Reply::No, b"the right one".to_vec());
    let (reply, tail) = plugin.reply();
    assert!(matches!(reply, Reply::No) && tail == b"the right one", "{reply:?}");
}

#[test]
fn a_request_that_only_a_newer_kr_knows_is_refused() {
    let plugin = Plugin::start("newer", limits());
    plugin.fault("unknown", &[]);
    assert!(matches!(plugin.reply().0, Reply::Failed { error: Error::NotAllowed, .. }));
}

#[test]
fn a_request_that_the_host_forgets_fails() {
    let plugin = Plugin::start("forgets", limits());
    plugin.ask(forget("a"), &[]);
    plugin.hear("the request", |heard| matches!(heard, Heard::Want(..)).then_some(()));
    plugin.kept.asked.lock().unwrap().clear();
    assert!(matches!(plugin.reply().0, Reply::Failed { error: Error::Gone, .. }));
}

#[test]
fn a_new_start_gives_back_its_memory() {
    let plugin = Plugin::start("memory", limits());
    let instance = plugin.instance.as_ref().unwrap();
    assert!(instance.memory() < 8 << 20);
    plugin.fault("hold", &[]);
    plugin.fault("saved", b"");
    plugin.told("saved");
    assert!(instance.memory() > 40 << 20, "{}", instance.memory());
    instance.renew();
    assert_eq!(plugin.down().why, None);
    plugin.told("start 2");
    plugin.fault("saved", b"");
    plugin.told("saved");
    assert!(instance.memory() < 8 << 20, "{}", instance.memory());
}

#[test]
fn it_starts_again_only_when_nobody_waits_for_it_and_misses_nothing() {
    let plugin = Plugin::start("renews", limits());
    let instance = plugin.instance.as_ref().unwrap();
    plugin.ask(forget("a"), &[]);
    plugin.hear("the request", |heard| matches!(heard, Heard::Want(..)).then_some(()));
    instance.renew();
    for n in 0..100_u8 {
        plugin.fault("saved", &[n]);
        if n == 50 {
            std::thread::sleep(Duration::from_millis(200));
            plugin.kept.asked.lock().unwrap().pop().unwrap().done();
        }
    }
    let (mut next, mut ended) = (0, None);
    plugin.hear("the last event", |heard| {
        match heard {
            Heard::Told(told, tail) if told == "saved" => {
                assert_eq!(tail, &[next]);
                next += 1;
            }
            Heard::Down(down) => {
                assert_eq!((&down.why, down.again), (&None, true));
                ended = Some(next);
            }
            _ => {}
        }
        (next == 100).then_some(())
    });
    if ended.is_none() {
        plugin.down();
    }
    assert!(ended.is_none_or(|at| at > 50), "it ended at {ended:?} while somebody waited");
    plugin.fault("saved", b"after");
    assert_eq!(plugin.told("saved"), b"after");
}

/// The host tells the next one of all that is open, so this would come to it twice.
#[test]
fn a_new_start_waits_until_all_that_was_told_is_heard() {
    let plugin = Plugin::start("renews-last", limits());
    let held = plugin.kept.asked.lock().unwrap();
    plugin.fault("flood-log", &[]);
    plugin.instance.as_ref().unwrap().renew();
    plugin.fault("saved", b"before");
    drop(held);
    let first = plugin.hear("the event or the end", |heard| match heard {
        Heard::Told(told, _) if told == "saved" => Some("the event"),
        Heard::Down(_) => Some("the end"),
        _ => None,
    });
    assert_eq!(first, "the event");
    assert_eq!(plugin.down().why, None);
}

#[test]
fn a_wish_that_is_over_doesnt_hold_up_a_new_start() {
    let plugin = Plugin::start("renews-over", limits());
    plugin.tell(&Event::Person { id: 1, by: 0, wish: Wish::Stop });
    plugin.instance.as_ref().unwrap().renew();
    plugin.fault("saved", b"it waits");
    plugin.told("saved");
    // Nobody says so to it.
    plugin.kept.over.store(true, Relaxed);
    plugin.told("start 2");
}

#[test]
fn of_many_screens_it_gets_the_last_with_all_rows_that_changed() {
    let (kept, folder) = (Arc::<Kept>::default(), folder("screens"));
    let start = kept.saved.lock().unwrap();
    let plugin = Plugin::early("screens", code(), limits(), may(&folder), kept.clone(), folder);
    let row = |text: &str| Row { text: text.into(), ..Row::default() };
    let screen = |picture, rows: Vec<(u16, Row)>| {
        let rows = rows.into_iter().collect();
        let screen = Screen { picture, cols: 80, lines: 24, rows, ..Screen::default() };
        plugin.tell(&Event::Screen(screen));
    };
    screen(1, vec![(0, row("a")), (1, row("b"))]);
    screen(2, vec![(1, row("c"))]);
    screen(3, vec![(2, row("d"))]);
    plugin.fault("saved", &[]);
    drop(start);
    let told = plugin.told("screen");
    let (heard, _) = unpack::<Screen>(&told).unwrap();
    assert_eq!(heard.picture, 3);
    let rows: Vec<_> = heard.rows.into_iter().map(|(at, row)| (at, row.text)).collect();
    assert_eq!(rows, [(0, "a".into()), (1, "c".into()), (2, "d".into())]);
    plugin.hear("what comes behind", |heard| match heard {
        Heard::Told(told, _) => {
            assert_ne!(told, "screen", "one more than there is");
            (told == "saved").then_some(())
        }
        _ => None,
    });
}

#[test]
fn a_screen_that_would_fill_its_memory_is_left_out() {
    let plugin = Plugin::start("long-screen", limits());
    let row = Row { text: "x".repeat(limits().memory / 3), ..Row::default() };
    let rows = [(0, row)].into_iter().collect();
    plugin.tell(&Event::Screen(Screen { cols: 80, lines: 24, rows, ..Screen::default() }));
    plugin.fault("saved", &[]);
    plugin.hear("what comes behind", |heard| match heard {
        Heard::Told(told, _) => {
            assert_ne!(told, "screen");
            (told == "saved").then_some(())
        }
        Heard::Down(down) => panic!("{down:?}"),
        _ => None,
    });
}

#[test]
fn a_question_is_answered_by_a_copy_that_can_do_nothing_else() {
    let ask = |shell: &str| {
        let call = Call::Quote { shell: shell.into(), word: "a b".into() };
        code().ask(&call, b"1234")
    };
    assert_eq!(ask("sh"), Ok(Answer::Text { text: "'a b' 4".into() }));
    assert_eq!(ask("loop"), Err(Wrong::Work));
    assert_eq!(ask("send"), Err(Wrong::NotAllowed));
    assert_eq!(ask("clock"), Err(Wrong::NotAllowed));
    assert!(matches!(ask("panic"), Err(Wrong::Broke(_))));
}

#[test]
fn what_isnt_a_plugin_is_refused_with_a_reason() {
    let why = |bytes: &[u8]| Code::new(bytes).err().unwrap();
    println!("{}", why(b"#!/bin/sh"));
    // The smallest module there is.
    assert_eq!(why(b"\0asm\x01\0\0\0"), "it has no kr_alloc");
    let half = &module()[..module().len() / 2];
    println!("{}", why(half));
    // One that wants something else than we have: the name of an import is changed.
    let other = renamed(&[("send", "exec")]);
    assert_eq!(why(&other), "it wants kr.exec, which kr doesn't have");
}

/// The hostile module with another name for one of its functions, or for one of ours.
fn renamed(changes: &[(&str, &str)]) -> Vec<u8> {
    let mut module = module().to_vec();
    for (name, other) in changes {
        let name = [&[u8::try_from(name.len()).unwrap()], name.as_bytes()].concat();
        let mut places = module.windows(name.len()).enumerate();
        let (at, _) = places.find(|(_, part)| *part == name).unwrap();
        module[at + 1..at + name.len()].copy_from_slice(other.as_bytes());
    }
    module
}

#[test]
fn one_that_only_answers_questions_needs_nothing_else() {
    let code = Code::new(&renamed(&[("kr_start", "xx_start"), ("kr_handle", "xx_handle")]));
    let code = Arc::new(code.unwrap());
    let call = Call::Quote { shell: "sh".into(), word: "a".into() };
    assert_eq!(code.ask(&call, b""), Ok(Answer::Text { text: "'a' 0".into() }));
    assert!(code.only_answers() && !support::code().only_answers());
    let half = Code::new(&renamed(&[("kr_handle", "xx_handle")]));
    assert_eq!(half.err().unwrap(), "it has no kr_handle");
}

#[test]
fn a_module_brings_its_files_and_one_that_is_cut_off_is_refused() {
    let with = |files: &[u8]| {
        let name = b"\x0fkalareach.files";
        let mut module = module().to_vec();
        module.push(0);
        module.push(u8::try_from(name.len() + files.len()).unwrap());
        module.extend_from_slice(name);
        module.extend_from_slice(files);
        Code::new(&module)
    };
    assert!(code().files().is_empty() && with(b"").unwrap().files().is_empty());
    let files = b"\x04\0\0\0a.sh\x04\0\0\0one\n\x01\0\0\0b\0\0\0\0";
    let files = with(files).unwrap().files().to_vec();
    assert_eq!(files, [("a.sh".into(), "one\n".into()), ("b".into(), String::new())]);
    for damaged in [&b"\x04\0\0\0a.sh"[..], b"\x05\0\0\0a.sh", b"\xff\xff\xff\xffa", b"a"] {
        assert_eq!(with(damaged).err().unwrap(), "the list of its files is damaged");
    }
}

/// A request that anything can stand for.
fn forget(item: &str) -> Want {
    Want::Forget { item: item.to_owned(), text: String::new(), bad: false }
}
