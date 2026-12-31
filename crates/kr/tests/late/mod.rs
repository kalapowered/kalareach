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

/// Another phone of the same person.
async fn another_phone(machine: &Machine) -> (Arc<Core>, String) {
    let setup = CoreSetup {
        folder: machine.home.join("other phone").to_string_lossy().into_owned(),
        phone: "Riley's Pixel".into(),
        system: "Android 16".into(),
        version: "0.1.0 (1)".into(),
    };
    let core = Core::new(setup, Arc::new(Keychain::default())).expect("a core");
    core.active(true);
    let (_socket, code) = machine.show_code();
    let id = core.pair(code.link(), Arc::new(Phone::default())).await.expect("paired");
    (core, id)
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

/// The one phone ends the program, and what the other one wrote for it comes a moment later.
#[tokio::test(flavor = "multi_thread")]
async fn words_for_a_program_that_another_phone_has_ended_are_no_command() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    let (other, id) = another_phone(&machine).await;
    shell.prompt().await;
    *shell.phone.refused.lock().unwrap() = Some(Vec::new());
    for line in ["cat > notes", "cat > notes; sleep 3"] {
        shell.start_program(line).await;
        let front = shell.now().front;
        tokio::time::sleep(Duration::from_millis(500)).await;
        other.press(id.clone(), shell.session.clone(), front, vec!["ctrl+d".to_owned()]);
        wait("its end", || (shell.now().front != front).then_some(())).await;
        shell.says_late(front, "touch late");
        shell.refuses().await;
        shell.back().await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!machine.home.join("work/late").exists());
    }
}

/// Two lines come at once, and the program reads one and ends.
#[tokio::test(flavor = "multi_thread")]
async fn words_right_behind_the_last_line_that_a_program_read_are_no_command() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.run("echo zero").await;
    *shell.phone.refused.lock().unwrap() = Some(Vec::new());
    let reads = "sh -c 'read x; sleep 0.2; echo $x > notes'";
    for line in ["head -1 > notes", "head -1 > notes; sleep 2", reads, &format!("{reads}; sleep 2")]
    {
        shell.start_program(line).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        shell.say("first", Vec::new());
        shell.say("touch late", Vec::new());
        // The second one may still find the program there.
        let held = || shell.waits("touch late").filter(|row| row.2);
        let refused = || shell.phone.refused.lock().unwrap().as_mut()?.pop();
        wait("only the person sends it", || {
            (held().is_some() || refused().is_some()).then_some(())
        })
        .await;
        shell.back().await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!machine.home.join("work/late").exists());
        assert_eq!(std::fs::read_to_string(machine.home.join("work/notes")).unwrap(), "first\n");
        if let Some((row, ..)) = held() {
            shell.row("held/delete", &row).await;
            wait("no row", || held().is_none().then_some(())).await;
        }
    }
}

/// The program has ended, but not the command line that it was a part of.
#[tokio::test(flavor = "multi_thread")]
async fn words_for_one_program_of_a_line_are_no_command_behind_that_line() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    // Those of a line in which nothing reads are for the prompt.
    let sleeps = "sleep 1.5; sleep 1.5";
    shell.start_program(sleeps).await;
    let front = shell.now().front;
    wait("the next one", || (shell.now().front != front).then_some(())).await;
    shell.says_late(front, "echo ne''xt");
    assert_eq!(shell.done("echo ne''xt").await.output.trim(), "next");
    shell.over("echo ne''xt").await;

    *shell.phone.refused.lock().unwrap() = Some(Vec::new());
    let mut desk = Desk::opens(&machine, &shell.session);
    for (line, at_the_desk) in [("head -1 > notes; sleep 3", false), ("cat > notes; sleep 3", true)]
    {
        shell.start_program(line).await;
        let front = shell.now().front;
        tokio::time::sleep(Duration::from_millis(500)).await;
        match at_the_desk {
            true => desk.types("\x04"),
            false => shell.say("first", Vec::new()),
        }
        wait("the next one", || (shell.now().front != front).then_some(())).await;
        shell.says_late(front, "touch late");
        shell.refuses().await;
        shell.back().await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!machine.home.join("work/late").exists());
    }
}

/// Two programs of one line read. What was written for the first one is for nobody, and what a phone
/// sent before it had seen any of them is for the one in front.
#[tokio::test(flavor = "multi_thread")]
async fn words_for_the_first_of_two_that_read_are_no_command() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    *shell.phone.refused.lock().unwrap() = Some(Vec::new());
    let read = |name: &str| {
        std::fs::read_to_string(machine.home.join("work").join(name)).unwrap_or_default()
    };
    for (line, ended) in [
        ("head -1 > a; cat > b", false),
        ("head -1 > a; cat > b", true),
        ("head -1 > a; cat > b; sleep 3", true),
    ] {
        for unseen in [false, true] {
            let before = shell.now().front;
            shell.start_program(line).await;
            let first = shell.now().front;
            tokio::time::sleep(Duration::from_millis(500)).await;
            shell.say("one", Vec::new());
            wait("the second", || (shell.now().front != first).then_some(())).await;
            let second = shell.now().front;
            tokio::time::sleep(Duration::from_millis(500)).await;
            shell.say("two", Vec::new());
            wait("it has read", || (read("b") == "two\n").then_some(())).await;
            if ended {
                shell.press("ctrl+d");
                wait("its end", || (shell.now().front != second).then_some(())).await;
            }
            shell.says_late(if unseen { before } else { first }, "touch late");
            if unseen && !ended {
                wait("it reads", || (read("b") == "two\ntouch late\n").then_some(())).await;
            } else {
                shell.refuses().await;
            }
            if !ended {
                shell.press("ctrl+d");
            }
            shell.back().await;
            tokio::time::sleep(Duration::from_secs(1)).await;
            assert!(!machine.home.join("work/late").exists());
            assert_eq!(read("a"), "one\n");
        }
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
