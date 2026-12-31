// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What an instance leaves open for the next one.

use super::*;

/// The hook still waits, and so does the person's card.
#[tokio::test(flavor = "multi_thread")]
async fn a_question_waits_for_an_instance_that_takes_long() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    small(&machine.home);
    machine.restart();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.run(&format!("export KR={}", env!("CARGO_BIN_EXE_kr"))).await;
    shell.start_program("./small").await;
    shell.kind(SessionKind::Agent).await;
    shell.say("run later", Vec::new());
    let ask = shell.asked("later").await;
    *shell.phone.refused.lock().unwrap() = Some(Vec::new());
    shell.say("break", Vec::new());
    shell.notes("started 1 times before").await;
    tokio::time::sleep(Duration::from_secs(11)).await;
    let asks: Vec<String> = shell.questions().into_iter().map(|ask| ask.id).collect();
    assert_eq!(asks, [ask.as_str()]);
    let yes = Answer::Allow { always: None };
    shell.core.answer(shell.machine.clone(), ask, yes).await.expect("answered");
    shell.wrote("ran it").await;
    assert_eq!(shell.wrote_count("ran it"), 1);
}

/// A plugin may read the last lines of its program after the end, and note the conversation only
/// then. If it is the computer that goes down the next start offers that, and else the person has
/// left it.
#[tokio::test(flavor = "multi_thread")]
async fn a_conversation_that_is_noted_after_the_end_is_soon_forgotten() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    small(&machine.home);
    machine.restart();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.start_program("./small").await;
    shell.kind(SessionKind::Agent).await;
    shell.say("note late", Vec::new());
    shell.say("leave", Vec::new());
    shell.wrote("noted it late").await;
    let noted = || {
        let list = std::fs::read(machine.home.join(".kalareach/sessions.json")).unwrap();
        let list: serde_json::Value = serde_json::from_slice(&list).unwrap();
        list["sessions"].as_array().unwrap().iter().any(|one| one["agent"].is_object())
    };
    wait("it is kept", || noted().then_some(())).await;
    tokio::time::sleep(Duration::from_secs(32)).await;
    assert!(!noted());
}
