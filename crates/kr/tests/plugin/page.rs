// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A page that somebody opened to read. It waits for nothing.

use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn a_page_is_read_on_a_phone_and_closed_there() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    small(&machine.home);
    machine.restart();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.start_program("./small").await;
    shell.kind(SessionKind::Agent).await;
    shell.say("hello", Vec::new());
    shell.wrote("you said hello").await;
    // Opened at the computer. That somebody typed there takes no key from the phone.
    let holder = between::socket(&machine.home, &shell.session);
    let mut desk = kr_hold::Conn::connect(&holder, "desk", true).unwrap();
    desk.attach(kr_hold::From::Now).unwrap();
    desk.sender().unwrap().input(1, b"pages\r").unwrap();

    let open = |name: &str| {
        shell.questions().into_iter().find_map(|ask| match ask.what {
            AskWhat::InTerminal { page: Some(page), rows, keys, seen, .. } if page == name => {
                Some((ask.id, rows, keys, seen))
            }
            _ => None,
        })
    };
    let needs = || matches!(shell.now().state, SessionState::NeedsYou { .. });
    let press = |id: &str, seen: u64, key: &str| {
        let key = Answer::Key { key: key.to_owned(), seen };
        shell.core.answer(shell.machine.clone(), id.to_owned(), key)
    };
    let (id, rows, keys, first) = wait("the page", || open("Usage")).await;
    // Whole, although it has more lines than rows, and with no key that could buy something.
    assert_eq!(rows, ["3 of 5", "1 of 9", "", "buy credits: b"]);
    assert_eq!(keys, ["right", "esc"]);
    assert!(press(&id, first, "enter").await.is_err());
    // Nothing waits for the person, and so nothing says so.
    assert!(!needs(), "{:?}", shell.now().state);
    press(&id, first, "right").await.unwrap();
    let (next, ..) = wait("the other page", || open("Status")).await;
    assert_eq!(next, id, "it is the same card");
    // Closed from the first picture, which the phone may still show.
    press(&id, first, "esc").await.unwrap();
    shell.wrote("closed Status").await;
    wait("no card", || shell.questions().is_empty().then_some(())).await;

    // A dialog in the place of a page is another card: whoever put the page away hears of it.
    desk.sender().unwrap().input(2, b"pages\r").unwrap();
    let (id, ..) = wait("the page once more", || open("Usage")).await;
    desk.sender().unwrap().input(3, b"d").unwrap();
    let dialog = || shell.questions().into_iter().find(|ask| !ask.what.is_page());
    assert_ne!(wait("a dialog there", dialog).await.id, id);
    // A key that the person has just pressed there may close it.
    desk.sender().unwrap().input(4, b"p").unwrap();
    let (id, .., seen) = wait("the page after it", || open("Usage")).await;
    desk.sender().unwrap().input(5, b"q").unwrap();
    let held = press(&id, seen, "esc").await.unwrap_err();
    assert!(format!("{held:?}").contains("typed already"), "{held:?}");
    desk.sender().unwrap().input(6, b"\x1b").unwrap();
    shell.wrote("closed Usage").await;

    // What does wait says so as before.
    shell.say("slowly", Vec::new());
    wait("the dialog", || (!shell.questions().is_empty()).then_some(())).await;
    wait("its state", || needs().then_some(())).await;
}
