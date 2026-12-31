// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A message that went out isn't offered to a person as one to send, whatever the main process that
//! sent it had written down when it ended.

use super::*;
use kr_hold::proto::Request;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};

fn holder(home: &Path, session: &str) -> kr_hold::Conn {
    kr_hold::Conn::connect(&between::socket(home, session), "test", false).unwrap()
}

/// What the holder has of the session, and the bytes behind it.
fn whole(home: &Path, session: &str) -> (Value, Vec<u8>) {
    let (_, blob) = holder(home, session).ask(Request::named(0, "stashed", "kr"), &[]).unwrap();
    let head = 8 + u32::from_be_bytes(blob[4..8].try_into().unwrap()) as usize;
    (serde_json::from_slice(&blob[8..head]).unwrap(), blob[head..].to_vec())
}

/// Changes what the holder has of the session.
fn change(home: &Path, session: &str, change: impl FnOnce(&mut Value)) {
    let (mut head, rest) = whole(home, session);
    change(&mut head);
    let mut holder = holder(home, session);
    let (_, before) = holder.ask(Request::named(0, "stashed", "kr"), &[]).unwrap();
    let head = serde_json::to_vec(&head).unwrap();
    let len = (head.len() as u32).to_be_bytes();
    let blob = [&before[..4], &len, &head, &rest].concat();
    holder.ask(Request::named(0, "stash", "kr"), &blob).unwrap();
}

/// The rows of the conversation that the holder has, which is all that a version from before
/// plugins reads.
fn kept(home: &Path, session: &str) -> Vec<Item> {
    serde_json::from_value(whole(home, session).0["talk"]["items"].clone()).unwrap()
}

/// The number of the process that an instance has said it follows.
fn followed(item: Item) -> Option<i32> {
    item.id.strip_prefix("start-")?.split('-').next()?.parse().ok()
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
    let program = wait("the program", || shell.items().into_iter().find_map(followed)).await;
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
    shell.notes("This message may not have arrived.").await;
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

/// The program and its module end sooner than the holder has written down that the message arrived.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_that_ends_its_program_has_arrived() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    small(&machine.home);
    machine.restart();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    for _ in 0..3 {
        shell.start_program("./small").await;
        shell.kind(SessionKind::Agent).await;
        *shell.phone.refused.lock().unwrap() = Some(Vec::new());
        shell.say("leave", Vec::new());
        shell.prompt().await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        let refused = shell.phone.refused.lock().unwrap().take();
        assert!(refused.as_ref().is_some_and(Vec::is_empty), "{refused:?}");
    }
}

/// Its program ends while no main process is there, and its module had kept nothing. The message
/// never went out, so it is the person's to send.
async fn a_message_is_left_behind(suspended: bool) {
    let mut machine = Machine::start();
    start_files(&machine.home);
    small(&machine.home);
    machine.restart();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.start_program("./small").await;
    shell.kind(SessionKind::Agent).await;
    let program = wait("the program", || shell.items().into_iter().find_map(followed)).await;
    // SAFETY: a program that this test started.
    let send = |signal| assert_eq!(unsafe { libc::kill(program, signal) }, 0);
    *shell.phone.refused.lock().unwrap() = Some(Vec::new());
    shell.say("wait", Vec::new());
    wait("work", || matches!(shell.now().state, SessionState::Working { .. }).then_some(())).await;
    shell.say("for later", Vec::new());
    let home = machine.home.clone();
    wait("the message", || waits(&kept(&home, &shell.session), "for later")).await;
    if suspended {
        send(libc::SIGTSTP);
        let in_front = || whole(&home, &shell.session).0["program"].as_u64();
        wait("the shell in front", || (in_front() == Some(0)).then_some(())).await;
    }
    machine.kill_and(|home| {
        send(libc::SIGKILL);
        change(home, &shell.session, |head| {
            (head["plugins"], head["over"]) = (json!([]), Value::Null);
        });
    });
    machine.status();
    let held = || waits(&shell.items(), "for later").filter(|held| *held);
    wait("the held message", held).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_for_an_agent_that_ended_unseen_is_held() {
    a_message_is_left_behind(false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_for_a_suspended_agent_that_ended_unseen_is_held() {
    a_message_is_left_behind(true).await;
}

/// An update was taken back and came again. The version in between leaves the list of what was on
/// its way as it was, and doesn't say of its own messages that their agent may have them.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_of_an_earlier_version_is_never_offered_again() {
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
    let (home, session) = (machine.home.clone(), shell.session.clone());
    wait("the message", || waits(&kept(&home, &session), "for later")).await;
    machine.kill_and(|home| {
        change(home, &session, |head| {
            head["plugins"] = json!([]);
            for message in head["talk"]["queued"].as_object_mut().unwrap().values_mut() {
                let message = message.as_object_mut().unwrap();
                assert!(message.remove("of").is_some() && message.remove("sent").is_some());
            }
        });
        holder(home, &session).ask(Request::named(0, "stash", "sent"), b"[\"old\"]").unwrap();
    });
    machine.status();
    wait("the session as this version keeps it", || {
        let (head, _) = whole(&home, &session);
        let messages = head["talk"]["queued"].as_object()?;
        messages.values().all(|message| message["sent"] == true).then_some(())
    })
    .await;
    machine.kill_and(|_| ());
    machine.status();
    shell.notes("started 1 times before").await;
    assert_eq!(waits(&shell.items(), "for later"), Some(false));
}
