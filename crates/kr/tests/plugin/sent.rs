// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A message that went out isn't offered to a person as one to send, whatever the main process that
//! sent it had written down when it ended.

use super::*;
use kr_hold::proto::Request;
use std::sync::atomic::{AtomicBool, Ordering};

/// The rows of the conversation that the holder has, which is all that a version from before
/// plugins reads.
fn kept(home: &Path, session: &str) -> Vec<Item> {
    let mut holder =
        kr_hold::Conn::connect(&between::socket(home, session), "test", false).unwrap();
    let (_, blob) = holder.ask(Request::named(0, "stashed", "kr"), &[]).unwrap();
    let head = 8 + u32::from_be_bytes(blob[4..8].try_into().unwrap()) as usize;
    let head: serde_json::Value = serde_json::from_slice(&blob[8..head]).unwrap();
    serde_json::from_value(head["talk"]["items"].clone()).unwrap()
}

/// Whether there is such a row that waits, and whether a stop holds it.
fn waits(items: &[Item], words: &str) -> Option<bool> {
    items.iter().find_map(|item| match &item.what {
        What::Said { text, queued: true, held, .. } if text == words => Some(*held),
        _ => None,
    })
}

/// Waits until the program has written this, without a moment for anything else.
fn written(home: &Path, words: &str) {
    let book = home.join(".small/book.jsonl");
    let since = Instant::now();
    while !std::fs::read_to_string(&book).unwrap_or_default().contains(words) {
        assert!(since.elapsed() < SOON, "the program didn't write {words}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Loses the first question for what was on its way, as when a holder has no time for an answer.
fn loses_a_question(home: &Path, session: &str) {
    let lost = AtomicBool::new(false);
    between::stand(home, session, move |bytes| {
        let asks = String::from_utf8_lossy(bytes);
        let asks = asks.contains("\"stashed\"") && asks.contains("\"sent\"");
        !asks || lost.swap(true, Ordering::Relaxed)
    });
}

/// The program reads a message and says nothing on its screen, and then it and the main process end.
async fn a_message_that_may_have_arrived(between: impl FnOnce(&Path, &str)) {
    let mut machine = Machine::start();
    start_files(&machine.home);
    small(&machine.home);
    machine.restart();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.start_program("./small").await;
    shell.kind(SessionKind::Agent).await;
    let start = |item: Item| item.id.strip_prefix("start-")?.split('-').next()?.parse().ok();
    let program: i32 = wait("the program", || shell.items().into_iter().find_map(start)).await;
    *shell.phone.refused.lock().unwrap() = Some(Vec::new());
    shell.say("doze", Vec::new());
    wait("work", || matches!(shell.now().state, SessionState::Working { .. }).then_some(())).await;
    shell.say("for later", Vec::new());
    // What the holder has says that it waits, and nothing newer comes before the end.
    let home = machine.home.clone();
    wait("the message", || waits(&kept(&home, &shell.session), "for later")).await;
    std::fs::write(home.join("work/wake"), "").unwrap();
    written(&home, "heard for later");
    machine.kill_and(|home| {
        // SAFETY: a program that this test started.
        assert_eq!(unsafe { libc::kill(program, libc::SIGKILL) }, 0);
        between(home, &shell.session);
    });
    // Has it look for sessions that it couldn't take in.
    machine.status();
    shell.notes("Nobody knows whether this message arrived.").await;
    let items = shell.items();
    assert_eq!(waits(&items, "for later"), None, "{items:?}");
    let said = |item: &Item| matches!(&item.what, What::Said { text, .. } if text == "for later");
    assert_eq!(items.iter().filter(|item| said(item)).count(), 1, "{items:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_may_have_arrived_is_not_offered_again() {
    a_message_that_may_have_arrived(|_, _| ()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn no_answer_does_not_say_that_nothing_was_sent() {
    a_message_that_may_have_arrived(loses_a_question).await;
}

/// The version from before plugins goes on with the session when an update is taken back.
#[tokio::test(flavor = "multi_thread")]
async fn a_held_message_that_was_sent_is_no_longer_held_for_an_earlier_version() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    small(&machine.home);
    machine.restart();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.start_program("./small").await;
    shell.kind(SessionKind::Agent).await;
    *shell.phone.refused.lock().unwrap() = Some(Vec::new());
    shell.say("wait", Vec::new());
    wait("work", || matches!(shell.now().state, SessionState::Working { .. }).then_some(())).await;
    shell.say("for later", Vec::new());
    wait("the message", || waits(&shell.items(), "for later")).await;
    let (id, session) = (shell.machine.clone(), shell.session.clone());
    let stop = shell.core.run(id, session.clone(), shell.now().front, "small/stop".into(), None);
    stop.await.expect("stopped");
    let home = machine.home.clone();
    wait("the held message", || waits(&kept(&home, &session), "for later").filter(|held| *held))
        .await;
    let held = |item: Item| matches!(&item.what, What::Said { held: true, .. }).then_some(item.id);
    let item = shell.items().into_iter().find_map(held).unwrap();
    let (core, id, front) = (shell.core.clone(), shell.machine.clone(), shell.now().front);
    let _sent = tokio::spawn({
        let session = session.clone();
        async move { core.run(id, session, front, "held/send".into(), Some(item)).await }
    });
    written(&home, "you said for later");
    machine.kill_and(|home| {
        assert_ne!(waits(&kept(home, &session), "for later"), Some(true));
    });
}
