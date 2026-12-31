// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The clock of the computer goes back after somebody has typed there.

use super::*;

/// The holder says then that the last key is still to come.
#[tokio::test(flavor = "multi_thread")]
async fn a_card_is_answered_also_after_the_clock_went_back() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    small(&machine.home);
    machine.restart();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.start_program("./small").await;
    shell.kind(SessionKind::Agent).await;
    // It reads by then. What is typed as it takes the terminal is lost.
    shell.say("hello", Vec::new());
    shell.wrote("you said hello").await;
    let holder = between::socket(&machine.home, &shell.session);
    let mut desk = kr_hold::Conn::connect(&holder, "desk", true).unwrap();
    desk.attach(kr_hold::From::Now).unwrap();
    desk.sender().unwrap().input(1, b"from the desk\r").unwrap();
    shell.wrote("you said from the desk").await;
    drop(desk);
    machine.kill_and(|home| {
        between::stand(home, &shell.session, |bytes| {
            // The first digit of the time: some thirty years later.
            let time = b"\"typed\":1";
            let at = bytes.windows(time.len()).position(|here| here == time);
            if let Some(at) = at {
                bytes[at + time.len() - 1] = b'2';
            }
            true
        });
    });
    shell.say("slowly", Vec::new());
    let card = || {
        shell.questions().into_iter().find_map(|ask| match ask.what {
            AskWhat::InTerminal { seen, .. } => Some((ask.id, seen)),
            _ => None,
        })
    };
    let (ask, seen) = wait("the dialog", card).await;
    let key = Answer::Key { key: "1".to_owned(), seen };
    shell.core.answer(shell.machine.clone(), ask, key).await.unwrap();
    std::fs::write(machine.home.join("work/next"), "").unwrap();
    shell.wrote("chose once").await;
}
