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
    wait("it is kept", || noted(&machine).then_some(())).await;
    tokio::time::sleep(Duration::from_secs(32)).await;
    assert!(!noted(&machine));
}

/// Whether a conversation would open again after a restart of the computer.
fn noted(machine: &Machine) -> bool {
    let list = std::fs::read(machine.home.join(".kalareach/sessions.json")).unwrap();
    let list: serde_json::Value = serde_json::from_slice(&list).unwrap();
    list["sessions"].as_array().unwrap().iter().any(|one| one["agent"].is_object())
}

/// What one that has ended says of its own conversation is no word about the next one's.
#[tokio::test(flavor = "multi_thread")]
async fn one_that_has_left_takes_no_conversation_from_the_next() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    small(&machine.home);
    machine.restart();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.start_program("./small").await;
    shell.kind(SessionKind::Agent).await;
    shell.say("note nothing late", Vec::new());
    shell.say("leave", Vec::new());
    shell.prompt().await;
    shell.start_program("./small").await;
    shell.kind(SessionKind::Agent).await;
    shell.say("note now", Vec::new());
    wait("it is kept", || noted(&machine).then_some(())).await;
    assert_eq!(shell.wrote_count("noted nothing late"), 0);
    shell.wrote("noted nothing late").await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(noted(&machine));
}

/// A person sees how long something has worked or waited. Another main process changes nothing of it,
/// however the last one ended.
#[tokio::test(flavor = "multi_thread")]
async fn a_turn_and_a_question_are_as_old_as_before_a_restart() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    small(&machine.home);
    machine.restart();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.run(&format!("export KR={}", env!("CARGO_BIN_EXE_kr"))).await;
    shell.start_program("./small").await;
    shell.kind(SessionKind::Agent).await;
    let kept = || tokio::time::sleep(Duration::from_secs(3));

    shell.say("wait", Vec::new());
    let works = || match shell.now().state {
        SessionState::Working { since } => Some(since),
        _ => None,
    };
    let first = wait("work", works).await;
    // What the next instance reads as well, and takes for news.
    let word = "{\"id\":\"word\",\"text\":\"\",\"by\":\"work\"}\n";
    std::fs::write(machine.home.join(".small/book.jsonl"), word).unwrap();
    let since = wait("its word", || works().filter(|since| *since > first)).await;
    kept().await;
    machine.kill();
    shell.notes("started 1 times before").await;
    // Its first word about the turn comes behind that.
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(works(), Some(since));
    let (id, session, front) = (&shell.machine, &shell.session, shell.now().front);
    let stop = shell.core.run(id.clone(), session.clone(), front, "small/stop".to_owned(), None);
    stop.await.expect("stopped");
    shell.wrote("stopped by b'\\x1b'").await;

    shell.say("run make", Vec::new());
    let ask = shell.asked("make").await;
    let asked = || shell.questions().into_iter().find(|now| now.id == ask).map(|now| now.since);
    let since = asked().expect("a question");
    for (crash, before) in [(false, 2), (true, 3), (true, 4)] {
        // The last one goes before the question has long been back.
        if before < 4 {
            kept().await;
        }
        match crash {
            true => machine.kill(),
            false => machine.restart(),
        }
        shell.notes(&format!("started {before} times before")).await;
        assert_eq!(wait("the question", asked).await, since, "{before}");
    }
    assert_eq!(*shell.phone.gone.lock().unwrap(), [""; 0]);
    assert_eq!(shell.now().state, SessionState::NeedsYou { since });
    let yes = Answer::Allow { always: None };
    shell.core.answer(shell.machine.clone(), ask, yes).await.expect("answered");
    shell.wrote("ran it").await;
}

/// The list names what waits in a session for the person. What an agent asked before it left is not
/// the next one's.
#[tokio::test(flavor = "multi_thread")]
async fn the_next_agent_asks_nothing_that_the_one_before_did() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    small(&machine.home);
    machine.restart();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.start_program("./small").await;
    shell.kind(SessionKind::Agent).await;
    // On a slow computer the program makes its folder only after it counts as an agent.
    let folder = machine.home.join(".small");
    wait("its folder", || folder.exists().then_some(())).await;
    let book = folder.join("book.jsonl");
    let line = "{\"id\":\"asks\",\"text\":\"It is ready.\\n\\nShall I push?\",\"by\":\"small\"}\n";
    std::fs::write(&book, line).unwrap();
    wait("its question", || (shell.now().detail == "Shall I push?").then_some(())).await;
    let mut desk = crate::late::Desk::opens(&machine, &shell.session);
    desk.types("leave\r");
    shell.prompt().await;
    std::fs::remove_file(&book).unwrap();
    shell.start_program("./small").await;
    shell.kind(SessionKind::Agent).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(![shell.now().detail, shell.now().line].contains(&"Shall I push?".to_owned()));
}
