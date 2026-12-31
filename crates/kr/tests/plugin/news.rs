// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a program has to say to a person who is somewhere else.

use super::*;
use kr_net::testing::pushed;
use kr_wire::push::NoteWhat;

impl Shell {
    /// The notifications with these words that this phone got so far.
    fn notified(&self, words: &str) -> Vec<OpenedNote> {
        // Those for the phones of other tests don't open with our keys.
        let ours = |sealed: &String| open_note(sealed.clone(), self.keys.clone()).ok();
        let all = pushed().clone();
        all.iter().filter_map(ours).filter(|opened| opened.note.body == words).collect()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_phone_that_is_away_is_told_what_the_program_has_to_say() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    small(&machine.home);
    machine.restart();
    let (shell, _talk, _watch) = start(&mut machine).await;
    let token = PushToken::Fcm { token: "this phone".into() };
    shell.core.set_push_token(Some(token)).await.expect("registered");
    wait("the pass", || shell.core.push_waiting().is_empty().then_some(())).await;
    shell.prompt().await;
    shell.start_program("python3 -u ./small").await;
    shell.kind(SessionKind::Agent).await;

    shell.say("news later", Vec::new());
    wait("work", || matches!(shell.now().state, SessionState::Working { .. }).then_some(())).await;
    let connected = |yes: bool| {
        let cards = shell.phone.cards.lock().unwrap();
        ((cards[0].link == MachineLink::Connected) == yes).then_some(())
    };
    shell.core.active(false);
    wait("the phone to go", || connected(false)).await;
    // The machine hears of that a moment later.
    tokio::time::sleep(Duration::from_secs(1)).await;
    std::fs::write(machine.home.join("work/away"), "").unwrap();
    let opened = wait("the notification", || shell.notified("The tea is cold").pop()).await;
    assert!(opened.note.title.starts_with("Small on "), "{}", opened.note.title);
    assert_eq!((opened.note.what, &opened.note.session), (NoteWhat::Finished, &shell.session));

    // Words that stand in the conversation anyway ring too.
    std::fs::write(machine.home.join("work/gone"), "").unwrap();
    wait("the next one", || shell.notified("The tea is gone").pop()).await;

    // Each stands in the conversation once, also when the module reads all of it again.
    shell.core.active(true);
    shell.wrote("The tea is gone").await;
    machine.restart();
    shell.notes("1 times").await;
    // Who looks at the conversation reads it there.
    shell.say("news", Vec::new());
    shell.wrote("The tea is ready").await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(shell.wrote_count("The tea is cold"), 1);
    assert_eq!(shell.wrote_count("The tea is gone"), 1);
    assert_eq!(shell.notified("The tea is cold").len(), 1);
    assert!(shell.notified("The tea is ready").is_empty());
}
