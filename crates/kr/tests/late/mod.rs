// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a person wrote for a program, and that arrives after the program has ended.

use super::*;

/// A window at the desk.
pub struct Desk {
    window: kr_hold::Conn,
    typed: u64,
}

impl Desk {
    pub fn opens(machine: &Machine, session: &str) -> Desk {
        let socket = machine.home.join(".kalareach/run/s").join(session);
        let mut window = kr_hold::Conn::connect(&socket, "desk", true).unwrap();
        window.attach(kr_hold::From::Now).unwrap();
        Desk { window, typed: 0 }
    }

    pub fn types(&mut self, keys: &str) {
        self.typed += 1;
        self.window.sender().unwrap().input(self.typed, keys.as_bytes()).unwrap();
    }
}

impl Shell {
    /// Says it as a phone that still sees what had this number.
    fn says_late(&self, front: u64, text: &str) {
        let (machine, session) = (self.machine.clone(), self.session.clone());
        self.core.say(machine, session, front, text.to_owned(), Vec::new(), When::Queue);
    }

    /// The phone hears that it wasn't sent, and why.
    async fn refuses(&self) {
        let refusal = || self.phone.refused.lock().unwrap().as_mut()?.pop();
        let (_, why) = wait("the refusal", refusal).await;
        assert_eq!(why, "The program changed before this arrived, so nothing was done.");
    }
}

/// Somebody at the desk ends a program that reads, and may start the next command at once.
#[tokio::test(flavor = "multi_thread")]
async fn words_for_a_program_that_the_desk_has_ended_are_no_command() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.run("echo zero").await;
    *shell.phone.refused.lock().unwrap() = Some(Vec::new());
    // Whoever ends it on the phone means the prompt with the next line.
    shell.start_program("cat > notes").await;
    let front = shell.now().front;
    tokio::time::sleep(Duration::from_millis(500)).await;
    shell.press("ctrl+d");
    wait("it has ended", || (shell.now().front != front).then_some(())).await;
    shell.says_late(front, "echo ne''xt");
    assert_eq!(shell.done("echo ne''xt").await.output.trim(), "next");
    shell.over("echo ne''xt").await;

    let mut desk = Desk::opens(&machine, &shell.session);
    for next in ["", "sleep 3\r"] {
        shell.start_program("cat > notes").await;
        let front = shell.now().front;
        tokio::time::sleep(Duration::from_millis(500)).await;
        desk.types("\x04");
        tokio::time::sleep(Duration::from_millis(400)).await;
        if !next.is_empty() {
            desk.types(next);
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
        shell.says_late(front, "touch late");
        shell.refuses().await;
        shell.back().await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!machine.home.join("work/late").exists());
    }
}

/// It has read one line of a phone, and ends by itself before the next one is there.
#[tokio::test(flavor = "multi_thread")]
async fn words_behind_the_last_line_that_a_program_read_are_no_command() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.run("echo zero").await;
    *shell.phone.refused.lock().unwrap() = Some(Vec::new());
    for pause in [50, 1000] {
        shell.start_program("head -1 > notes").await;
        let front = shell.now().front;
        tokio::time::sleep(Duration::from_millis(500)).await;
        shell.say("first", Vec::new());
        let notes = machine.home.join("work/notes");
        wait("it has read", || {
            let notes = std::fs::read_to_string(&notes).unwrap_or_default();
            (notes == "first\n").then_some(())
        })
        .await;
        tokio::time::sleep(Duration::from_millis(pause)).await;
        shell.says_late(front, "touch late");
        shell.refuses().await;
        shell.back().await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!machine.home.join("work/late").exists());
        std::fs::remove_file(&notes).unwrap();
    }
}

/// The start file waits a moment for an answer and goes on without one.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_that_the_start_file_waited_for_no_longer_is_no_command() {
    let mut machine = Machine::start();
    let asks = "bash -c 'read -t 4 -p \"Update now? [Y/n] \" x'; touch ~/over; sleep 3";
    start_with(&machine.home, asks, asks, asks);
    let (shell, _talk, _watch) = start(&mut machine).await;
    *shell.phone.refused.lock().unwrap() = Some(Vec::new());
    shell.carded("Update now? [Y/n]").await;
    let front = shell.now().front;
    let over = machine.home.join("over");
    wait("no answer came", || over.exists().then_some(())).await;
    tokio::time::sleep(Duration::from_millis(700)).await;
    shell.says_late(front, "touch late");
    // Where the phone sees no other program by then, the person has to look at it first.
    let refused = || !shell.phone.refused.lock().unwrap().as_ref().unwrap().is_empty();
    let held = || shell.waits("touch late").is_some_and(|row| row.2);
    wait("it isn't sent", || (refused() || held()).then_some(())).await;
    shell.prompt().await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!machine.home.join("work/late").exists());
}
