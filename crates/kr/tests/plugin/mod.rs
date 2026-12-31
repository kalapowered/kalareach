// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A program whose plugin is a WebAssembly module, in a real session.

mod between;
mod clock;
mod left;
mod news;
mod page;
mod sent;

use super::*;
use std::process::Command;
use std::sync::OnceLock;

/// The plugin's module. The first test that needs it builds it for all of them: on a Mac every cargo
/// puts the finished file in its place anew, and another test would find none at that moment.
fn module() -> &'static Path {
    static BUILT: OnceLock<PathBuf> = OnceLock::new();
    BUILT.get_or_init(|| {
        let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("plugins");
        let build = Command::new(env!("CARGO"))
            .args(["build", "--release", "--locked"])
            .args(["--target", "wasm32-unknown-unknown", "--target-dir"])
            .arg(&target)
            .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/plugin/small"))
            .status();
        assert!(build.unwrap().success());
        target.join("wasm32-unknown-unknown/release/small.wasm")
    })
}

/// Puts the plugin where a person's own plugins are, and its program into the folder of the work.
fn small(home: &Path) {
    let own = home.join(".kalareach/plugins");
    std::fs::create_dir_all(&own).unwrap();
    std::fs::copy(module(), own.join("small.wasm")).unwrap();
    let program = home.join("work/small");
    std::fs::create_dir_all(home.join("work")).unwrap();
    std::fs::write(&program, include_str!("small.py")).unwrap();
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(&program, mode).unwrap();
}

impl Shell {
    async fn wrote(&self, text: &str) {
        wait(text, || {
            let items = self.items().into_iter();
            let mut wrote = items.filter_map(|item| match item.what {
                What::Wrote { text, .. } => Some(text),
                _ => None,
            });
            wrote.any(|wrote| wrote == text).then_some(())
        })
        .await;
    }

    async fn notes(&self, wanted: &str) {
        wait(wanted, || {
            let notes = |item: &Item| matches!(&item.what, What::Note { text, .. } if text.contains(wanted));
            self.items().iter().any(notes).then_some(())
        })
        .await;
    }

    fn wrote_count(&self, text: &str) -> usize {
        let is =
            |item: &Item| matches!(&item.what, What::Wrote { text: wrote, .. } if wrote == text);
        self.items().iter().filter(|item| is(item)).count()
    }

    fn questions(&self) -> Vec<kr_wire::Ask> {
        let cards = self.phone.cards.lock().unwrap();
        cards.iter().flat_map(|card| card.asks.clone()).collect()
    }

    fn diff(&self, id: &str) -> String {
        let ask = self.questions().into_iter().find(|ask| ask.id == id);
        match ask.map(|ask| ask.what) {
            Some(AskWhat::Permission { diff, .. }) => diff.unwrap_or_default(),
            _ => String::new(),
        }
    }

    /// The question that waits on the phone, by its words.
    async fn asked_in_words(&self, words: &str) -> String {
        wait(words, || {
            self.questions().into_iter().find_map(|ask| match &ask.what {
                AskWhat::Question { questions } => (questions[0].text == words).then_some(ask.id),
                _ => None,
            })
        })
        .await
    }

    /// The question that waits on the phone, by its command.
    async fn asked(&self, command: &str) -> String {
        wait(command, || {
            let cards = self.phone.cards.lock().unwrap();
            let mut asks = cards.iter().flat_map(|card| &card.asks);
            let ask = asks.find(
                |ask| matches!(&ask.what, AskWhat::Permission { detail, .. } if detail == command),
            );
            ask.map(|ask| ask.id.clone())
        })
        .await
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_module_follows_its_program() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    small(&machine.home);
    machine.restart();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    let kr = env!("CARGO_BIN_EXE_kr");
    // Its folder is where its variable says.
    shell.start_program(&format!("KR={kr} SMALL_HOME=$HOME/moved python3 -u ./small")).await;
    shell.kind(SessionKind::Agent).await;

    // Words, and what came back. It never said that it takes files, so no phone sends it one.
    assert!(!shell.now().takes_files);
    shell.say("good morning", Vec::new());
    shell.wrote("you said good morning").await;
    assert!(shell.items().iter().any(|item| matches!(
        &item.what,
        What::Said { text, queued: false, .. } if text == "good morning"
    )));

    // Python runs it, so its version is asked of Python with everything up to its own name.
    shell.say("version", Vec::new());
    shell.wrote("version: small 3 in moved").await;

    // Its module may show its screen in place of messages, for as long as it says so.
    shell.say("rows", Vec::new());
    shell.shows(">").await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(shell.now().kind, SessionKind::Screen);
    shell.say("messages", Vec::new());
    shell.kind(SessionKind::Agent).await;

    // Questions, with both answers.
    for (allow, wrote) in [(true, "ran it"), (false, "didn't run it")] {
        shell.say("run make", Vec::new());
        let ask = shell.asked("make").await;
        let answer = match allow {
            true => Answer::Allow { always: None },
            false => Answer::Deny { say: None },
        };
        shell.core.answer(shell.machine.clone(), ask, answer).await.expect("answered");
        shell.wrote(wrote).await;
    }

    // The module fails while a question waits. That stays on the phone, and its answer counts.
    shell.say("run more", Vec::new());
    let ask = shell.asked("more").await;
    *shell.phone.refused.lock().unwrap() = Some(Vec::new());
    shell.say("break", Vec::new());
    wait("the end of the module", || {
        let refused = shell.phone.refused.lock().unwrap();
        refused.as_ref().is_some_and(|refused| !refused.is_empty()).then_some(())
    })
    .await;
    assert_eq!(shell.asked("more").await, ask);
    let before = shell.wrote_count("ran it");
    shell.core.answer(shell.machine.clone(), ask, Answer::Allow { always: None }).await.unwrap();
    wait("ran it again", || (shell.wrote_count("ran it") > before).then_some(())).await;

    // Stop is Esc here, and the program goes on.
    shell.say("wait", Vec::new());
    wait("work", || matches!(shell.now().state, SessionState::Working { .. }).then_some(())).await;
    let (id, session, front) = (&shell.machine, &shell.session, shell.now().front);
    let stop = shell.core.run(id.clone(), session.clone(), front, "small/stop".to_owned(), None);
    stop.await.expect("stopped");
    shell.wrote("stopped by b'\\x1b'").await;

    // The main process is started again, and so is the module, which gets back what it saved.
    shell.notes("1 times").await;
    machine.restart();
    shell.say("still there", Vec::new());
    shell.wrote("you said still there").await;
    shell.notes("2 times").await;
}

/// They are more than one message to a phone holds.
#[tokio::test(flavor = "multi_thread")]
async fn a_phone_that_comes_back_gets_all_of_many_long_questions() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    small(&machine.home);
    machine.restart();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    let kr = env!("CARGO_BIN_EXE_kr");
    shell.start_program(&format!("KR={kr} python3 -u ./small")).await;
    shell.kind(SessionKind::Agent).await;
    shell.say("ask much", Vec::new());
    let come = async || {
        // Each has a while of its own, for they are long.
        for number in 1..=18 {
            let come = || shell.phone.cards.lock().unwrap()[0].asks.len() >= number;
            wait("a question", || come().then_some(())).await;
        }
    };
    come().await;

    let connected = |yes: bool| {
        let cards = shell.phone.cards.lock().unwrap();
        ((cards[0].link == MachineLink::Connected) == yes).then_some(())
    };
    shell.core.active(false);
    wait("the phone to go", || connected(false)).await;
    shell.core.active(true);
    wait("the phone to come back", || connected(true)).await;
    come().await;
    assert!(shell.questions().iter().all(|ask| !ask.partly_shown));
    let ask = shell.questions().swap_remove(17).id;
    let no = Answer::Deny { say: None };
    shell.core.answer(shell.machine.clone(), ask, no).await.expect("answered");

    let status = machine::kr(&machine.home).arg("status").output().unwrap();
    assert!(status.status.success(), "{}", String::from_utf8_lossy(&status.stderr));
}

/// Those of both sessions together are more than one message to a phone holds.
#[tokio::test(flavor = "multi_thread")]
async fn a_phone_that_comes_back_gets_as_many_buttons_as_it_can_take() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    small(&machine.home);
    machine.restart();
    let (shell, _talk, _watch) = start(&mut machine).await;
    let folder = Some(machine.home.join("work").to_string_lossy().into_owned());
    let other = shell.core.start(shell.machine.clone(), None, folder, false).await.unwrap();
    machine.sessions.push(other.clone());

    let card = || shell.phone.cards.lock().unwrap()[0].clone();
    let now = |id: &str| card().sessions.into_iter().find(|one| one.id == id);
    let buttons = |id: &str| now(id).map_or(Vec::new(), |now| now.commands);
    let say = |id: &str, text: &str| {
        let (machine, front) = (shell.machine.clone(), now(id).unwrap().front);
        shell.core.say(machine, id.to_owned(), front, text.to_owned(), Vec::new(), When::Queue);
    };
    for id in [&shell.session, &other] {
        wait("the prompt", || (!buttons(id).is_empty()).then_some(())).await;
        say(id, "python3 -u ./small");
        wait("small", || now(id).filter(|now| now.kind == SessionKind::Agent)).await;
        say(id, "many buttons");
        wait("its buttons", || (buttons(id).len() > 200).then_some(())).await;
    }

    shell.core.active(false);
    wait("the phone to go", || (card().link != MachineLink::Connected).then_some(())).await;
    shell.core.active(true);
    wait("the phone to come back", || (card().link == MachineLink::Connected).then_some(())).await;
    for id in [&shell.session, &other] {
        let has = buttons(id);
        let (first, last) = (has.first().unwrap(), has.last().unwrap());
        assert_eq!((&*first.id, &*last.id), ("small/many-0", "small/many-3000"));
        let short = "ü".repeat(300) + "…";
        assert_eq!(first.hint, short);
        let Does::Pick { choices, .. } = &first.does else { panic!("{first:?}") };
        assert!(choices.len() > 40 && choices.iter().all(|one| one.detail == short));
    }
    let status = machine::kr(&machine.home).arg("status").output().unwrap();
    assert!(status.status.success(), "{}", String::from_utf8_lossy(&status.stderr));
    shell.button("small/many-7", None).await;
    shell.wrote("pressed many-7").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn nobody_joins_a_stand_in_for_a_module_that_has_given_up() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    small(&machine.home);
    machine.restart();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.start_program("python3 -u ./small").await;
    shell.kind(SessionKind::Agent).await;
    shell.say("stand", Vec::new());
    shell.wrote("stands there").await;
    shell.say("join", Vec::new());
    shell.wrote("gave it up").await;
    // Only now it can be joined, and that place is for whoever asks next.
    shell.say("listen", Vec::new());
    shell.wrote("nobody came").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stop_waits_for_nothing_and_a_program_that_crashes_leaves_nothing_behind() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    small(&machine.home);
    machine.restart();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.start_program("./small").await;
    shell.kind(SessionKind::Agent).await;
    let works = || matches!(shell.now().state, SessionState::Working { .. }).then_some(());

    // The module waits ten seconds for the prompt before it gives this message up.
    shell.say("wait", Vec::new());
    wait("work", works).await;
    *shell.phone.refused.lock().unwrap() = Some(Vec::new());
    shell.say("later", Vec::new());
    wait("the message", || {
        let waits = |item: Item| matches!(item.what, What::Said { queued: true, .. });
        shell.items().into_iter().any(waits).then_some(())
    })
    .await;
    // Its Stop comes from the same phone.
    let (id, session, front) = (&shell.machine, &shell.session, shell.now().front);
    let stop = shell.core.run(id.clone(), session.clone(), front, "small/stop".to_owned(), None);
    stop.await.expect("stopped");
    shell.wrote("stopped by b'\\x1b'").await;
    let why = wait("what became of the message", || {
        let refused = shell.phone.refused.lock().unwrap();
        Some(refused.as_ref()?.first()?.1.clone())
    })
    .await;
    assert_eq!(why, "Small didn't take that.");

    shell.say("crash", Vec::new());
    wait("work", works).await;
    shell.prompt().await;
    // Nobody looks for what a program starts that isn't there any more.
    #[cfg(target_os = "linux")]
    {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let before = machine.worked();
        tokio::time::sleep(Duration::from_secs(4)).await;
        let worked = machine.worked() - before;
        assert!(worked < Duration::from_millis(400), "{worked:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_message_stays_with_the_process_that_it_is_for() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    small(&machine.home);
    machine.restart();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.start_program("./small").await;
    shell.kind(SessionKind::Agent).await;
    // The program is busy for longer than the module waits, and so the message is held.
    *shell.phone.refused.lock().unwrap() = Some(Vec::new());
    shell.say("wait", Vec::new());
    wait("work", || matches!(shell.now().state, SessionState::Working { .. }).then_some(())).await;
    shell.say("for the first", Vec::new());
    let held = || {
        shell.items().into_iter().find_map(|item| match item.what {
            What::Said { text, held: true, .. } if text == "for the first" => Some(item.id),
            _ => None,
        })
    };
    let item = wait("the held message", held).await;
    shell.wrote("waited").await;
    let send = || {
        let (id, session, front) = (&shell.machine, &shell.session, shell.now().front);
        let send = Some(item.clone());
        shell.core.run(id.clone(), session.clone(), front, "held/send".to_owned(), send)
    };

    // Behind another one, it isn't that one's to have.
    shell.say("sleep", Vec::new());
    shell.prompt().await;
    shell.start_program("./small").await;
    shell.kind(SessionKind::Agent).await;
    let refused = send().await.expect_err("not for this one");
    assert!(refused.to_string().contains("the other Small"), "{refused}");
    shell.say("leave", Vec::new());
    shell.prompt().await;

    shell.start_program("fg").await;
    shell.kind(SessionKind::Agent).await;
    send().await.expect("sent");
    shell.wrote("you said for the first").await;
}

/// The shell can go elsewhere while a program is stopped, which stays where it is.
#[tokio::test(flavor = "multi_thread")]
async fn a_module_asks_from_the_folder_of_its_program() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    small(&machine.home);
    std::fs::create_dir(machine.home.join("other")).unwrap();
    std::fs::write(machine.home.join("work/tea.txt"), "black tea\n").unwrap();
    machine.restart();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.run(&format!("export KR={}", env!("CARGO_BIN_EXE_kr"))).await;
    shell.start_program("./small").await;
    shell.kind(SessionKind::Agent).await;
    let began = shell.now().folder;
    shell.say("sleep", Vec::new());
    shell.prompt().await;
    shell.run("cd ../other").await;
    wait("the other folder", || shell.now().folder.ends_with("/other").then_some(())).await;
    shell.start_program("fg").await;
    shell.kind(SessionKind::Agent).await;

    shell.say("run make", Vec::new());
    let first = shell.asked("make").await;
    let shown = |id: &str| shell.questions().into_iter().find(|ask| ask.id == id).unwrap();
    assert_eq!(shown(&first).folder, began);
    let yes = || Answer::Allow { always: None };
    shell.core.answer(shell.machine.clone(), first, yes()).await.expect("answered");
    shell.wrote("ran it").await;

    // Its files are still those of the folder that it was started in.
    shell.say("edit", Vec::new());
    let path = machine.home.join("work/tea.txt").canonicalize().unwrap().display().to_string();
    let second = shell.asked(&path).await;
    assert!(!shown(&second).see_first, "{:?}", shown(&second));
}

/// The shell is at its prompt, and before anybody has looked who is in front, the module says that
/// its program works. Nothing would take that back until the next command.
#[tokio::test(flavor = "multi_thread")]
async fn a_program_that_has_left_the_terminal_does_not_work_there() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    small(&machine.home);
    machine.restart();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    let unseen = machine.home.join("work/unseen");
    machine.kill_and(|home| {
        let (unseen, prompt) = (unseen.clone(), std::sync::atomic::AtomicBool::new(false));
        between::stand(home, &shell.session, move |bytes| {
            let passes = String::from_utf8_lossy(bytes);
            if passes.contains("\x1b]133;A") && unseen.exists() {
                prompt.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            // Nobody hears from now on who is in front.
            while passes.contains("\"op\":\"info\"")
                && prompt.load(std::sync::atomic::Ordering::Relaxed)
                && unseen.exists()
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            true
        });
    });
    // Has it look for sessions that it couldn't take in.
    machine.status();
    shell.start_program("./small").await;
    shell.kind(SessionKind::Agent).await;
    shell.say("sleep unseen", Vec::new());
    wait("the prompt", || {
        let ended = |item: Item| match item.what {
            What::Ran { title, state, .. } if title == "./small" => {
                (!matches!(state, RunState::Running | RunState::Open)).then_some(())
            }
            _ => None,
        };
        shell.items().into_iter().find_map(ended)
    })
    .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let word = "{\"id\":\"late\",\"text\":\"\",\"by\":\"work\"}\n";
    std::fs::write(machine.home.join(".small/book.jsonl"), word).unwrap();
    let works = || matches!(shell.now().state, SessionState::Working { .. });
    // Under load the last look may have come just before the prompt. Then its word counts for nothing.
    let gone = || shell.now().kind == SessionKind::Shell;
    wait("its word", || (works() || gone()).then_some(())).await;
    std::fs::remove_file(unseen).unwrap();
    shell.back().await;
    wait("rest", || (!works()).then_some(())).await;
}

/// A session is saved when its output pauses, and that of this program doesn't.
#[tokio::test(flavor = "multi_thread")]
async fn what_a_stop_held_is_held_after_a_crash_while_the_program_draws() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    small(&machine.home);
    machine.restart();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.start_program("./small").await;
    shell.kind(SessionKind::Agent).await;
    shell.say("draw", Vec::new());
    wait("work", || matches!(shell.now().state, SessionState::Working { .. }).then_some(())).await;
    let is = |wanted: bool| {
        shell.items().iter().any(|item| {
            matches!(&item.what, What::Said { text, queued: true, held, .. }
                if text == "for later" && *held == wanted)
        })
    };
    *shell.phone.refused.lock().unwrap() = Some(Vec::new());
    shell.say("for later", Vec::new());
    wait("the message", || is(false).then_some(())).await;
    let (id, session, front) = (&shell.machine, &shell.session, shell.now().front);
    let stop = shell.core.run(id.clone(), session.clone(), front, "small/stop".to_owned(), None);
    stop.await.expect("stopped");
    assert!(is(true), "{:?}", shell.items());

    machine.kill();
    let starts = || shell.items().iter().filter(|item| item.id.starts_with("start-")).count();
    wait("the next instance", || (starts() == 2).then_some(())).await;
    shell.wrote("drawn").await;
    assert!(is(true), "{:?}", shell.items());

    // What a person deleted doesn't come back either.
    let said = |item: &Item| matches!(&item.what, What::Said { text, .. } if text == "for later");
    let item = shell.items().iter().find(|item| said(item)).expect("a message").id.clone();
    let (id, session, front) = (&shell.machine, &shell.session, shell.now().front);
    let delete = "held/delete".to_owned();
    let deleted = shell.core.run(id.clone(), session.clone(), front, delete, Some(item));
    deleted.await.expect("deleted");
    machine.kill();
    wait("the next instance", || (starts() == 3).then_some(())).await;
    assert!(!shell.items().iter().any(said), "{:?}", shell.items());
}

/// The module has the words and hasn't done anything with them yet.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_holds_words_that_a_module_takes_up_only_after_it() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    small(&machine.home);
    machine.restart();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.start_program("./small").await;
    shell.kind(SessionKind::Agent).await;
    shell.say("good morning", Vec::new());
    shell.wrote("you said good morning").await;
    *shell.phone.refused.lock().unwrap() = Some(Vec::new());
    shell.say("late tea", Vec::new());
    tokio::time::sleep(Duration::from_millis(400)).await;
    let (id, session, front) = (&shell.machine, &shell.session, shell.now().front);
    let stop = shell.core.run(id.clone(), session.clone(), front, "small/stop".to_owned(), None);
    stop.await.expect("stopped");
    let held = wait("the message", || {
        shell.items().into_iter().find(|item| {
            matches!(&item.what, What::Said { text, queued: true, held: true, .. }
                if text == "late tea")
        })
    })
    .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(shell.wrote_count("you said late tea"), 0);
    // It is the person's to send.
    let send = "held/send".to_owned();
    let sent = shell.core.run(id.clone(), session.clone(), front, send, Some(held.id));
    sent.await.expect("sent");
    shell.wrote("you said late tea").await;
}

/// A busy computer shows the program in front before it reads that its line has started.
#[tokio::test(flavor = "multi_thread")]
async fn a_program_that_came_before_its_mark_is_not_waited_for() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    small(&machine.home);
    machine.restart();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    // From a key, so that the shell says nothing of it.
    let bind = match shell.name.as_str() {
        "zsh" => "pick() { ./small </dev/tty }; zle -N pick; bindkey '^G' pick",
        "bash" => r#"bind -x '"\C-g": ./small'"#,
        _ => return,
    };
    // bash 3.2 says of a program from a key too that it starts, so nothing is read late there.
    if shell.run("echo ${BASH_VERSINFO-5}").await.output.trim() == "3" {
        return;
    }
    shell.run(bind).await;
    let size = TermSize { cols: 80, rows: 24 };
    let (id, session) = (shell.machine.clone(), shell.session.clone());
    let terminal = shell.core.terminal(id, session, size, shell.phone.clone());
    terminal.type_in(b"\x07".to_vec());
    shell.kind(SessionKind::Agent).await;
    shell.say("mark", Vec::new());
    shell.wrote("marked").await;
    shell.say("good morning", Vec::new());
    shell.wrote("you said good morning").await;
}

/// A module waits for the keyboard and gives up before it has it.
#[tokio::test(flavor = "multi_thread")]
async fn a_wait_for_the_keyboard_that_is_given_up_leaves_it_free() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    small(&machine.home);
    machine.restart();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.start_program("./small").await;
    shell.kind(SessionKind::Agent).await;
    shell.say("busy", Vec::new());
    wait("work", || matches!(shell.now().state, SessionState::Working { .. }).then_some(())).await;
    shell.say("grab", Vec::new());
    shell.wrote("read b'x'").await;
    // The key of a card is typed by the host.
    shell.say("choose", Vec::new());
    let (card, seen) = wait("the dialog", || {
        shell.questions().into_iter().find_map(|ask| match ask.what {
            AskWhat::InTerminal { seen, .. } => Some((ask.id, seen)),
            _ => None,
        })
    })
    .await;
    // One that only moves shows nothing here, and the next still goes in: a card's own keys are not
    // what somebody typed beside it.
    for key in ["down", "down", "1"] {
        let key = Answer::Key { key: key.to_owned(), seen };
        shell.core.answer(shell.machine.clone(), card.clone(), key).await.expect("typed");
        tokio::time::sleep(Duration::from_millis(2100)).await;
    }
    shell.wrote("chose with b'\\x1b[B\\x1b[B\\r'").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_module_asks_about_files_and_starts_its_program_again() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    small(&machine.home);
    machine.restart();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.run(&format!("export KR={}", env!("CARGO_BIN_EXE_kr"))).await;
    shell.start_program("./small").await;
    shell.kind(SessionKind::Agent).await;

    // A yes is for what was shown: the whole line, as it is in the file then.
    let tea = machine.home.join("work/tea.txt");
    std::fs::write(&tea, "a cup of black tea\n").unwrap();
    shell.say("edit", Vec::new());
    let path = tea.canonicalize().unwrap().display().to_string();
    let first = shell.asked(&path).await;
    assert_eq!(shell.diff(&first), "-a cup of black tea\n+a cup of green tea\n");
    std::fs::write(&tea, "two cups of black tea\n").unwrap();
    let yes = || Answer::Allow { always: None };
    let early = shell.core.answer(shell.machine.clone(), first.clone(), yes()).await;
    assert!(early.is_err(), "{early:?}");
    let second = wait("the file as it is now", || {
        let asks = shell.questions();
        let diff = "-two cups of black tea\n+two cups of green tea\n";
        asks.into_iter().find(|ask| ask.id != first && shell.diff(&ask.id) == diff)
    })
    .await;
    assert!(second.changed.starts_with("The file changed. Look again."), "{}", second.changed);
    shell.core.answer(shell.machine.clone(), second.id, yes()).await.unwrap();
    shell.wrote("edited").await;

    // It changes while no `kr` is there to see it, and the yes comes from a notification of before.
    shell.say("edit", Vec::new());
    let third = shell.asked(&path).await;
    machine.restart_after(|_| std::fs::write(&tea, "a pot of black tea\n").unwrap());
    let fourth = wait("the file as it is by then", || {
        let asks = shell.questions();
        let diff = "-a pot of black tea\n+a pot of green tea\n";
        asks.into_iter().find(|ask| shell.diff(&ask.id) == diff)
    })
    .await;
    assert_ne!(fourth.id, third);
    let late = shell.core.answer(shell.machine.clone(), third, yes()).await;
    assert!(late.is_err(), "{late:?}");
    assert_eq!(shell.wrote_count("edited"), 1);
    shell.core.answer(shell.machine.clone(), fourth.id, yes()).await.unwrap();
    wait("the other edit", || (shell.wrote_count("edited") == 2).then_some(())).await;

    // A file that goes as a whole has no line to show, but the yes is for the one of then as well.
    shell.say("write", Vec::new());
    let fifth = shell.asked(&path).await;
    std::fs::write(&tea, "a whole teapot\n").unwrap();
    let early = shell.core.answer(shell.machine.clone(), fifth.clone(), yes()).await;
    assert!(early.is_err(), "{early:?}");
    let sixth = wait("the question about the file of now", || {
        shell.questions().into_iter().find(|ask| ask.id != fifth)
    })
    .await;
    shell.core.answer(shell.machine.clone(), sixth.id, yes()).await.unwrap();
    shell.wrote("written").await;

    // Its dialog wants arrow keys, and the phone says what they lead to.
    shell.say("choose", Vec::new());
    let (id, rows, seen) = wait("the dialog", || {
        shell.questions().into_iter().find_map(|ask| match ask.what {
            AskWhat::InTerminal { rows, seen, .. } => Some((ask.id, rows, seen)),
            _ => None,
        })
    })
    .await;
    assert_eq!(rows, ["Which tea?", "1 black", "2 green"]);
    let green = Answer::Key { key: "2".to_owned(), seen };
    shell.core.answer(shell.machine.clone(), id, green).await.unwrap();
    shell.wrote("chose with b'\\x1b[B\\r'").await;

    // What it starts to listen has a card. What another session starts in its folder meanwhile hasn't.
    let folder = Some(machine.home.join("work").to_string_lossy().into_owned());
    let other = shell.core.start(shell.machine.clone(), None, folder, false).await.unwrap();
    machine.sessions.push(other.clone());
    let front = wait("the other shell", || {
        let cards = shell.phone.cards.lock().unwrap();
        let mut sessions = cards.iter().flat_map(|card| &card.sessions);
        let there = sessions.find(|one| one.id == other && !one.commands.is_empty());
        there.map(|one| one.front)
    })
    .await;
    shell.say("wait", Vec::new());
    wait("work", || matches!(shell.now().state, SessionState::Working { .. }).then_some(())).await;
    let serve = r#"python3 -c "import socket, time; s = socket.create_server(('127.0.0.1', 0)); open('port', 'w').write(str(s.getsockname()[1])); time.sleep(60)""#;
    let id = shell.machine.clone();
    shell.core.say(id, other, front, serve.to_owned(), Vec::new(), When::Queue);
    let port = machine.home.join("work/port");
    let theirs = wait("the other server", || std::fs::read_to_string(&port).ok()?.parse().ok());
    let theirs: u16 = theirs.await;
    let (id, session, front) = (&shell.machine, &shell.session, shell.now().front);
    let stop = shell.core.run(id.clone(), session.clone(), front, "small/stop".to_owned(), None);
    stop.await.expect("stopped");
    shell.say("serve", Vec::new());
    shell.wrote("serving").await;
    let ports = || {
        let up = |item: Item| match item.what {
            What::Link { port, up: true, .. } => Some(port),
            _ => None,
        };
        shell.items().into_iter().filter_map(up).collect::<Vec<_>>()
    };
    wait("the web app", || ports().iter().any(|port| *port != theirs).then_some(())).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(!ports().contains(&theirs), "{:?}", ports());

    // It can't open a file while it runs, so it is started again with it, but only for somebody who
    // waits for that.
    shell.say("open late", Vec::new());
    shell.wrote("late: false").await;
    let before = shell.now().front;
    shell.say("open tea.txt good morning", Vec::new());
    shell.wrote("opened tea.txt").await;
    shell.wrote("you said good morning").await;
    assert_ne!(shell.now().front, before);
}

/// A button is given up after five seconds. If the shell takes longer than that to say that nothing
/// stands at its prompt, nothing starts there any more.
#[tokio::test(flavor = "multi_thread")]
async fn a_program_does_not_start_again_for_somebody_who_gave_up() {
    let mut machine = Machine::start();
    let silent = "__kr_aside() { :; }";
    // bash 3.2 has no function for the line, and says that it is empty with others.
    let bash = format!("{silent}; __kr_flag() {{ :; }}; __kr_empty() {{ :; }}");
    start_with(&machine.home, &bash, silent, "function __kr_aside; end");
    small(&machine.home);
    machine.restart();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.start_program("./small").await;
    shell.kind(SessionKind::Agent).await;
    let (id, session, front) = (&shell.machine, &shell.session, shell.now().front);
    let again = shell.core.run(id.clone(), session.clone(), front, "small/again".to_owned(), None);
    assert!(again.await.is_err());
    shell.prompt().await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(shell.wrote_count("opened late.txt"), 0);
    // The prompt takes a line all the same.
    shell.run("echo here").await;
}

/// `KR_OLD`: a released `kr` from before `type_if`, which holds the session then. Its holder can't
/// look at the moment in which it types.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_is_typed_into_a_dialog_that_nobody_has_seen() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    small(&machine.home);
    let old = std::env::var_os("KR_OLD").map(|old| {
        machine.restart_as(&old);
        let mut socket = machine.socket();
        let start = serde_json::json!({ "do": "start", "folder": machine.home.join("work"), "window": false });
        machine::write(&mut socket, &serde_json::json!({ "to": "call", "call": start, "key": "old" }));
        machine::read(&mut socket).unwrap()["got"]["session"].as_str().unwrap().to_owned()
    });
    machine.restart();
    let (mut shell, mut talk, _watch) = start(&mut machine).await;
    if let Some(old) = old {
        machine.sessions.push(old.clone());
        shell.session = old;
        let (id, session) = (shell.machine.clone(), shell.session.clone());
        talk = shell.core.watch_conversation(id, session.clone(), shell.phone.clone());
        let is_it =
            || shell.phone.session.lock().unwrap().as_ref().is_some_and(|s| s.id == session);
        wait("the old session", || is_it().then_some(())).await;
        let holder = machine.home.join(".kalareach/run/s").join(&shell.session);
        let held = kr_hold::Conn::connect(&holder, "test", false).unwrap().info().unwrap();
        assert_ne!(held.version, env!("CARGO_PKG_VERSION"), "it isn't held by the older one");
    }
    shell.prompt().await;
    shell.start_program("./small").await;
    shell.kind(SessionKind::Agent).await;

    // The dialog comes while words are typed that are long. Nobody can say then whether they arrived.
    *shell.phone.refused.lock().unwrap() = Some(Vec::new());
    shell.say(&format!("long {}", "words ".repeat(1000)), Vec::new());
    shell.wrote("kept the rest").await;

    let dialogs = || {
        let asks = shell.questions().into_iter();
        let dialogs = asks.filter_map(|ask| match ask.what {
            AskWhat::InTerminal { seen, .. } => Some((ask.id, seen)),
            _ => None,
        });
        dialogs.collect::<Vec<_>>()
    };
    let card = async |not: String| {
        wait("the dialog", || dialogs().into_iter().find(|(id, _)| *id != not)).await
    };
    let press = |id: &str, seen: u64, key: &str| {
        let key = Answer::Key { key: key.to_owned(), seen };
        shell.core.answer(shell.machine.clone(), id.to_owned(), key)
    };

    // The program is slow to draw what comes next. One answer is all that it gets, and what is
    // pressed on the old card a moment before the next dialog must not be there for that.
    let next = machine.home.join("work/next");
    let told = |got: Result<(), Trouble>| got.expect_err("it has its answer").to_string();
    let press_again = async |id: &str, seen: u64, rounds: usize| {
        let (again, ()) = tokio::join!(press(id, seen, "1"), async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            std::fs::write(&next, "").unwrap();
        });
        let ended = || shell.wrote_count("chose once") + shell.wrote_count("paid");
        wait("the end", || (ended() == rounds).then_some(())).await;
        assert_eq!(shell.wrote_count("paid"), 0, "{again:?}");
        std::fs::remove_file(&next).unwrap();
        told(again)
    };
    shell.say("slowly", Vec::new());
    let (id, seen) = card(String::new()).await;
    assert!(press(&id, seen, "enter").await.is_err(), "it isn't on the card");
    press(&id, seen, "1").await.unwrap();
    tokio::time::sleep(Duration::from_millis(2300)).await;
    press_again(&id, seen, 1).await;

    // The same where the module fails, and its next instance says that the same dialog waits.
    shell.say("slowly", Vec::new());
    let (id, seen) = card(id).await;
    press(&id, seen, "1").await.unwrap();
    *shell.phone.refused.lock().unwrap() = Some(Vec::new());
    shell.say("break", Vec::new());
    wait("the end of the module", || {
        let refused = shell.phone.refused.lock().unwrap();
        refused.as_ref().is_some_and(|refused| !refused.is_empty()).then_some(())
    })
    .await;
    wait("no card", || dialogs().is_empty().then_some(())).await;
    // A phone has put the last one away, and would ring for no other with its id.
    let (id, seen) = card(id).await;
    let answered = press_again(&id, seen, 2).await;
    assert!(answered.starts_with("It was answered just now"), "{answered}");

    // The same where another main process has the card by then.
    shell.say("slowly", Vec::new());
    let (id, seen) = card(id).await;
    press(&id, seen, "1").await.unwrap();
    machine.kill();
    // Once it is there, it says so to somebody who has another picture of it.
    let there = async {
        loop {
            for (id, seen) in dialogs() {
                if told(press(&id, seen + 1, "1").await).starts_with("The screen changed") {
                    return (id, seen);
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    let there = tokio::time::timeout(Duration::from_secs(30), there).await;
    let (id, seen) = there.expect("the card again");
    let answered = press_again(&id, seen, 3).await;
    assert!(answered.starts_with("It was answered just now"), "{answered}");

    // The same where the answer is given at the computer.
    shell.say("slowly", Vec::new());
    let (mut id, seen) = card(id).await;
    let holder = machine.home.join(".kalareach/run/s").join(&shell.session);
    let mut desk = kr_hold::Conn::connect(&holder, "desk", true).unwrap();
    desk.attach(kr_hold::From::Now).unwrap();
    desk.sender().unwrap().input(1, b"\r").unwrap();
    tokio::time::sleep(Duration::from_millis(2300)).await;
    let answered = press_again(&id, seen, 4).await;
    assert!(answered.starts_with("Something was typed already"), "{answered}");
    drop(desk);

    // And where a phone gives it in the terminal itself.
    shell.say("slowly", Vec::new());
    let (new, seen) = card(id).await;
    id = new;
    shell.press("enter");
    tokio::time::sleep(Duration::from_millis(500)).await;
    let answered = press_again(&id, seen, 5).await;
    assert!(answered.starts_with("Something was typed already"), "{answered}");

    // Nobody has the session open, as with an answer from a notification, so it is drawn rarely.
    drop(talk);
    let book = machine.home.join(".small/book.jsonl");
    let wrote = || std::fs::read_to_string(&book).unwrap_or_default();
    let swap = machine.home.join("work/swap");
    for round in 0..6 {
        let before = wrote().lines().count();
        shell.say("swap", Vec::new());
        let next = card(id).await;
        std::fs::write(&swap, "").unwrap();
        tokio::time::sleep(Duration::from_millis(20 + round * 35)).await;
        let pressed = press(&next.0, next.1, "1").await;
        wait("the end of the round", || (wrote().lines().count() > before).then_some(())).await;
        assert!(!wrote().contains("paid\""), "round {round}: {pressed:?} in {}", wrote());
        std::fs::remove_file(&swap).unwrap();
        id = next.0;
    }
}

/// A locked phone rings for each, and names what is asked now.
#[tokio::test(flavor = "multi_thread")]
async fn a_dialog_that_takes_the_place_of_another_has_a_name_of_its_own() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    small(&machine.home);
    machine.restart();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.start_program("./small").await;
    shell.kind(SessionKind::Agent).await;
    shell.say("choose twice", Vec::new());
    let mut ids = Vec::new();
    for asked in ["Which tea?", "Which cup?"] {
        let dialog = || {
            shell.questions().into_iter().find_map(|ask| match ask.what {
                AskWhat::InTerminal { text, seen, .. } if text == asked => Some((ask.id, seen)),
                _ => None,
            })
        };
        let (id, seen) = wait("the dialog", dialog).await;
        let key = Answer::Key { key: "1".to_owned(), seen };
        shell.core.answer(shell.machine.clone(), id.clone(), key).await.unwrap();
        ids.push(id);
    }
    shell.wrote("chose twice").await;
    assert_ne!(ids[0], ids[1]);
}

/// The phone has said that nobody knows, and the person has looked or gone on since.
#[tokio::test(flavor = "multi_thread")]
async fn no_key_goes_in_after_the_phone_has_given_up() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    small(&machine.home);
    machine.restart();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.start_program("./small").await;
    shell.kind(SessionKind::Agent).await;
    let button = |button: &str| {
        let (id, session, front) = (&shell.machine, &shell.session, shell.now().front);
        shell.core.run(id.clone(), session.clone(), front, format!("small/{button}"), None)
    };
    let naps = async || {
        shell.say("nap", Vec::new());
        let works = || matches!(shell.now().state, SessionState::Working { .. }).then_some(());
        wait("work", works).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    let wake = machine.home.join("work/wake");
    let sleeps_on = async |rounds: usize| {
        tokio::time::sleep(Duration::from_millis(300)).await;
        std::fs::write(&wake, "").unwrap();
        wait("the end", || (shell.wrote_count("slept on") == rounds).then_some(())).await;
        std::fs::remove_file(&wake).unwrap();
    };

    naps().await;
    button("nudge").await.expect_err("it didn't read the key");
    sleeps_on(1).await;

    // The key of an answer stands behind the one of a Stop, for some of its time.
    naps().await;
    button("ask").await.unwrap();
    let ask = shell.asked_in_words("Wake it?").await;
    let reply = kr_wire::QuestionReply {
        question: "wake".to_owned(),
        choices: vec!["yes".to_owned()],
        text: None,
    };
    let yes = Answer::Replies { replies: vec![reply] };
    let (_, answered) = tokio::join!(button("stop"), async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        shell.core.answer(shell.machine.clone(), ask, yes).await
    });
    answered.expect_err("it didn't read the key");
    sleeps_on(2).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_module_fails_with_an_answer_in_its_hands() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    small(&machine.home);
    machine.restart();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.run(&format!("export KR={}", env!("CARGO_BIN_EXE_kr"))).await;
    shell.start_program("./small").await;
    shell.kind(SessionKind::Agent).await;

    // Nobody knows what it did with that, so the next one doesn't do it again: it asks.
    shell.say("milk", Vec::new());
    let oat = || {
        let choices = vec!["oat".to_owned()];
        let reply = kr_wire::QuestionReply { question: "milk".to_owned(), choices, text: None };
        Answer::Replies { replies: vec![reply] }
    };
    let first = shell.asked_in_words("Which milk?").await;
    let lost = shell.core.answer(shell.machine.clone(), first.clone(), oat()).await;
    assert!(lost.is_err(), "{lost:?}");
    let second = wait("the question again", || {
        shell.questions().into_iter().find(|ask| {
            ask.id != first && ask.changed.starts_with("Your answer may not have arrived.")
        })
    })
    .await;
    shell.core.answer(shell.machine.clone(), second.id, oat()).await.expect("answered");
    shell.notes("The milk is oat.").await;

    // A hook that still waits has printed nothing, so the next instance goes on with that answer.
    // The module can break before it has said that these words arrived, and then nobody knows.
    *shell.phone.refused.lock().unwrap() = Some(Vec::new());
    shell.say("run fail 1", Vec::new());
    let ask = shell.asked("fail 1").await;
    let yes = Answer::Allow { always: None };
    shell.core.answer(shell.machine.clone(), ask, yes).await.expect("answered");
    shell.wrote("ran it").await;
    shell.notes("2 times").await;
    assert_eq!(shell.wrote_count("ran it"), 1);

    // Nor does anybody know if the next one never asks again.
    shell.say("milk once", Vec::new());
    let ask = shell.asked_in_words("Which milk?").await;
    let lost = shell.core.answer(shell.machine.clone(), ask, oat()).await;
    assert!(matches!(lost, Err(Trouble::Refused { why: kr_wire::Why::Unsure, .. })), "{lost:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn words_for_a_program_that_starts_slowly_wait_for_it() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    small(&machine.home);
    machine.restart();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.run("export SMALL_SLOW=4").await;
    // It is in front, and draws nothing yet.
    shell.start_program("clear; ./small").await;
    shell.kind(SessionKind::Agent).await;
    shell.say("good morning", Vec::new());
    shell.wrote("you said good morning").await;
    assert_eq!(shell.wrote_count("you said good morning"), 1);
    // A Stop while it starts takes them back.
    shell.say("leave", Vec::new());
    shell.prompt().await;
    shell.start_program("clear; ./small").await;
    shell.kind(SessionKind::Agent).await;
    *shell.phone.refused.lock().unwrap() = Some(Vec::new());
    shell.say("good night", Vec::new());
    tokio::time::sleep(Duration::from_millis(500)).await;
    let (id, session, front) = (&shell.machine, &shell.session, shell.now().front);
    let stop = shell.core.run(id.clone(), session.clone(), front, "small/stop".to_owned(), None);
    stop.await.expect("stopped");
    wait("the words to come back", || {
        let refused = shell.phone.refused.lock().unwrap();
        refused.as_ref().is_some_and(|refused| !refused.is_empty()).then_some(())
    })
    .await;
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert_eq!(shell.wrote_count("you said good night"), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_module_that_took_much_memory_starts_anew() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    small(&machine.home);
    machine.restart();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.run(&format!("export KR={}", env!("CARGO_BIN_EXE_kr"))).await;
    shell.start_program("./small").await;
    shell.kind(SessionKind::Agent).await;
    shell.notes("0 times").await;
    shell.say("eat", Vec::new());
    shell.notes("1 times").await;
    // It goes on where the last one was, and hears hooks.
    shell.say("run make", Vec::new());
    let ask = shell.asked("make").await;
    let yes = Answer::Allow { always: None };
    shell.core.answer(shell.machine.clone(), ask, yes).await.expect("answered");
    shell.wrote("ran it").await;
    // Not again at once, however much it takes.
    shell.say("eat", Vec::new());
    shell.say("good morning", Vec::new());
    shell.wrote("you said good morning").await;
    let again =
        |item: &Item| matches!(&item.what, What::Note { text, .. } if text.contains("2 times"));
    assert!(!shell.items().iter().any(again));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_module_that_fails_too_often_is_left_alone() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    small(&machine.home);
    machine.restart();
    let (shell, talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.run(&format!("export KR={}", env!("CARGO_BIN_EXE_kr"))).await;
    shell.start_program("./small").await;
    shell.kind(SessionKind::Agent).await;
    let breaks = || async {
        *shell.phone.refused.lock().unwrap() = Some(Vec::new());
        shell.say("break", Vec::new());
        let refused = || shell.phone.refused.lock().unwrap().as_ref()?.first().cloned();
        let (said, why) = wait("the end of the module", refused).await;
        talk.cancel(said);
        why
    };
    let starts = || {
        let items = shell.items().into_iter();
        let notes = items.filter_map(|item| match item.what {
            What::Note { text, .. } if text.starts_with("Small's plugin has started") => Some(text),
            _ => None,
        });
        notes.collect::<Vec<_>>()
    };
    // What it saved may be what breaks it, so the last two begin without that.
    for (life, times) in [0, 1, 2, 0, 0].into_iter().enumerate() {
        // It is started again later each time, at last after half a minute.
        let since = Instant::now();
        while starts().len() == life {
            assert!(since.elapsed() < Duration::from_secs(60), "{life}: {:?}", starts());
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let note = format!("Small's plugin has started {times} times before.");
        assert_eq!(starts().last(), Some(&note));
        if life < 4 {
            breaks().await;
        }
    }
    // The last time it works on something, and something else waits.
    *shell.phone.refused.lock().unwrap() = Some(Vec::new());
    shell.say("wait", Vec::new());
    wait("work", || matches!(shell.now().state, SessionState::Working { .. }).then_some(())).await;
    shell.say("for later", Vec::new());
    let later = |hold: bool| {
        shell.items().iter().any(|item| {
            matches!(&item.what, What::Said { text, queued: true, held, .. }
                if text == "for later" && *held == hold)
        })
    };
    wait("the message", || later(false).then_some(())).await;
    shell.say("break", Vec::new());
    wait("the held message", || later(true).then_some(())).await;
    shell.kind(SessionKind::Screen).await;
    let lost = "KalaReach can't show this conversation any more. Small keeps running: go on in \
                Terminal. Start it again to get the conversation back.";
    shell.notes(lost).await;
    assert_eq!(shell.shows("* working").await.status, lost);
    wait("both that weren't sent", || {
        let refused = shell.phone.refused.lock().unwrap().clone()?;
        (refused.len() > 1).then(|| refused.iter().for_each(|(said, _)| talk.cancel(said.clone())))
    })
    .await;
    // Whatever else changes, it stays like that.
    let why = breaks().await;
    assert!(why.contains("This Small shows only in Terminal"), "{why}");
    let now = shell.now();
    assert_eq!((now.kind, now.state), (SessionKind::Screen, SessionState::Idle));
    assert!(!now.takes_files && !now.can_queue);
    let buttons: Vec<&str> = now.commands.iter().map(|button| button.id.as_str()).collect();
    assert_eq!(buttons, ["screen/escape", "screen/stop"]);
    shell.shows("* working").await;

    // Its own Stop is there, and Ctrl+C isn't, which may close such a program.
    let book = machine.home.join(".small/book.jsonl");
    let written = || std::fs::read_to_string(&book).unwrap_or_default();
    shell.press("ctrl+c");
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!written().contains("stopped by"), "Ctrl+C went in");
    shell.button("screen/stop", None).await;
    wait("its Stop", || written().contains(r"stopped by b'\\x1b'").then_some(())).await;

    // An Enter could allow what its screen asks, so only the terminal has one.
    let (id, session, phone) = (shell.machine.clone(), shell.session.clone(), shell.phone.clone());
    let terminal = shell.core.terminal(id, session, TermSize { cols: 80, rows: 24 }, phone);
    terminal.type_in(b"run make".to_vec());
    shell.press("enter");
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!written().contains("nobody said"), "the phone's Enter went in");

    // Its hook finds nobody, and it goes on by itself at once.
    terminal.type_in(b"\r".to_vec());
    wait("the hook without an answer", || written().contains("nobody said").then_some(())).await;

    // Nor has the card for that.
    terminal.type_in(b"pick\r".to_vec());
    let card = shell.carded("May I run make?").await;
    assert_eq!(card.keys, ["esc"]);
    let enter = Answer::Key { key: "enter".to_owned(), seen: card.seen };
    let went = shell.core.answer(shell.machine.clone(), card.ask.clone(), enter).await;
    assert!(went.is_err() && !written().contains("picked"), "{went:?}");
    shell.tap(&card, "esc").await;
    wait("the way back", || written().contains(r"picked with b'\\x1b'").then_some(())).await;

    // Another one that it starts has a module of its own.
    terminal.type_in(b"inside tea\r".to_vec());
    let ask = shell.asked("tea").await;
    shell.core.answer(shell.machine.clone(), ask, Answer::Allow { always: None }).await.unwrap();
    wait("the other's answer", || written().contains("the other ran it").then_some(())).await;
}

/// A phone hears what became of its answer, and a program is never left to wait for a module.
#[tokio::test(flavor = "multi_thread")]
async fn a_module_loses_a_hook_or_what_became_of_it() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    small(&machine.home);
    machine.restart();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.run(&format!("export KR={}", env!("CARGO_BIN_EXE_kr"))).await;
    shell.start_program("./small").await;
    shell.kind(SessionKind::Agent).await;
    let yes = || Answer::Allow { always: None };

    // The module may break before it can say that this went in.
    *shell.phone.refused.lock().unwrap() = Some(Vec::new());
    // The hook has printed it, whatever the module does then.
    shell.say("run print 0", Vec::new());
    let ask = shell.asked("print 0").await;
    shell.core.answer(shell.machine.clone(), ask, yes()).await.expect("it was printed");
    shell.wrote("ran it").await;

    // By now the phone has said that its answer didn't arrive, so nothing may run for it.
    shell.say("run wait", Vec::new());
    let ask = shell.asked("wait").await;
    let late = shell.core.answer(shell.machine.clone(), ask, yes()).await;
    assert!(late.is_err(), "{late:?}");
    shell.wrote("nobody said").await;
    assert_eq!(shell.wrote_count("ran it"), 1);

    // Nobody is ever asked about this one.
    shell.say("run lose", Vec::new());
    let began = Instant::now();
    while shell.wrote_count("nobody said") < 2 {
        let refused = shell.phone.refused.lock().unwrap().clone();
        assert!(began.elapsed() < Duration::from_secs(100), "it still waits: {refused:?}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // What it wants to be so before it types is nothing that this `kr` can look at.
    shell.say("secret", Vec::new());
    shell.wrote("the password: No { why: Reads }").await;
}

/// One bad question costs that question, not the whole conversation.
#[tokio::test(flavor = "multi_thread")]
async fn a_hook_that_ends_two_instances_is_let_go() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    small(&machine.home);
    machine.restart();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.run(&format!("export KR={}", env!("CARGO_BIN_EXE_kr"))).await;
    shell.start_program("./small").await;
    shell.kind(SessionKind::Agent).await;
    // The module may break before it can say that this went in.
    *shell.phone.refused.lock().unwrap() = Some(Vec::new());
    shell.say("run poison", Vec::new());
    shell.wrote("nobody said").await;
    // One of its own that the module passes on is nobody else's.
    shell.say("run not mine", Vec::new());
    wait("the end of it", || (shell.wrote_count("nobody said") == 2).then_some(())).await;
    shell.say("run make", Vec::new());
    let ask = shell.asked("make").await;
    shell.core.answer(shell.machine.clone(), ask, Answer::Allow { always: None }).await.unwrap();
    shell.wrote("ran it").await;
    let starts = shell.items().into_iter().filter(|item| item.id.starts_with("start-")).count();
    assert_eq!(starts, 3, "{:?}", shell.items());
}

/// A program that waits for a phone has nobody left to wait for then.
#[tokio::test(flavor = "multi_thread")]
async fn a_program_hears_that_the_last_phone_was_removed() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    small(&machine.home);
    machine.restart();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.run(&format!("export KR={}", env!("CARGO_BIN_EXE_kr"))).await;
    shell.start_program("./small").await;
    shell.kind(SessionKind::Agent).await;
    shell.say("run alone", Vec::new());
    let book = machine.home.join(".small/book.jsonl");
    let ended = || std::fs::read_to_string(&book).unwrap_or_default().contains("nobody said");
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(!ended());
    machine.remove(machine.status()["phones"][0]["id"].as_str().unwrap());
    wait("the end of it", || ended().then_some(())).await;
}

/// The folder of the kit that plugins are written with, as cargo has it for this `kr`.
fn kit() -> PathBuf {
    let asked = Command::new(env!("CARGO"))
        .args(["metadata", "--format-version", "1", "--locked"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output();
    let known: serde_json::Value = serde_json::from_slice(&asked.unwrap().stdout).unwrap();
    let mut packages = known["packages"].as_array().unwrap().iter();
    let kit = packages.find(|package| package["name"] == "kr-plugin").unwrap();
    Path::new(kit["manifest_path"].as_str().unwrap()).parent().unwrap().to_owned()
}

/// An example of the kit, and its program.
fn example(home: &Path, name: &str) {
    let kit = kit();
    // cargo takes what lies in its own folder for unchanged, whatever commit it is of. The folder around
    // the kit has the name of the commit there.
    let commit = kit.parent().unwrap().file_name().unwrap();
    let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("kit").join(commit);
    let build = Command::new(env!("CARGO"))
        .args(["build", "--release", "--locked", "--example", name])
        .args(["--target", "wasm32-unknown-unknown", "--target-dir"])
        .arg(&target)
        .current_dir(&kit)
        .status();
    assert!(build.unwrap().success());
    let own = home.join(".kalareach/plugins");
    std::fs::create_dir_all(&own).unwrap();
    let module = target.join(format!("wasm32-unknown-unknown/release/examples/{name}.wasm"));
    std::fs::copy(module, own.join(format!("{name}.wasm"))).unwrap();
    std::fs::create_dir_all(home.join("work")).unwrap();
    let program = kit.join("examples").join(name).join(name);
    std::fs::copy(program, home.join("work").join(name)).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_module_of_a_program_that_is_no_agent() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    example(&machine.home, "parrot");
    machine.restart();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.start_program("./parrot").await;
    shell.kind(SessionKind::Agent).await;
    let hello = || {
        let (id, session, front) = (&shell.machine, &shell.session, shell.now().front);
        shell.core.run(id.clone(), session.clone(), front, "parrot/hello".to_owned(), None)
    };

    shell.say("good morning", Vec::new());
    wait("work", || matches!(shell.now().state, SessionState::Working { .. }).then_some(())).await;
    assert!(hello().await.is_err(), "it is busy");
    shell.wrote("good morning!").await;
    wait("rest", || matches!(shell.now().state, SessionState::Finished { .. }).then_some(())).await;
    // What waits at a prompt has finished. It asks nothing.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let asks: usize = shell.phone.cards.lock().unwrap().iter().map(|card| card.asks.len()).sum();
    assert!(matches!(shell.now().state, SessionState::Finished { .. }), "{:?}", shell.now().state);
    assert_eq!(asks, 0);
    hello().await.expect("typed");
    shell.wrote("hello!").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_module_asks_for_a_program_that_is_no_agent() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    example(&machine.home, "todo");
    machine.restart();
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.start_program("./todo").await;
    shell.kind(SessionKind::Agent).await;
    shell.say("add milk", Vec::new());
    shell.wrote("1 on the list.").await;

    // The question is asked once, also when the main process is another one by then.
    shell.say("clear", Vec::new());
    let ask = shell.asked_in_words("Delete all 1?").await;
    machine.restart();
    assert_eq!(shell.asked_in_words("Delete all 1?").await, ask);
    let choices = vec!["Yes".to_owned()];
    let reply = kr_wire::QuestionReply { question: "delete".to_owned(), choices, text: None };
    let answer = Answer::Replies { replies: vec![reply] };
    shell.core.answer(shell.machine.clone(), ask.clone(), answer).await.expect("answered");
    shell.wrote("The list is empty.").await;
    let of = |item: Item| matches!(item.what, What::Asked { ask: of, .. } if of == ask);
    assert!(shell.items().into_iter().any(of), "the row and its card have one name");
    wait("rest", || matches!(shell.now().state, SessionState::Finished { .. }).then_some(())).await;
    assert!(shell.questions().is_empty());

    // Somebody answers in the terminal.
    shell.say("add eggs", Vec::new());
    wait("eggs", || (shell.wrote_count("1 on the list.") == 2).then_some(())).await;
    shell.say("clear", Vec::new());
    shell.asked_in_words("Delete all 1?").await;
    shell.say("n", Vec::new());
    shell.wrote("Nothing is deleted.").await;
    wait("no question", || shell.questions().is_empty().then_some(())).await;

    // The button offers what is on the list. The answer is in the log a moment before the prompt is
    // on the screen, and until then nothing is typed.
    let tick = || {
        let (id, session, front) = (&shell.machine, &shell.session, shell.now().front);
        let eggs = Some("eggs".to_owned());
        shell.core.run(id.clone(), session.clone(), front, "todo/done".to_owned(), eggs)
    };
    let answered = Instant::now();
    while let Err(refused) = tick().await {
        assert!(answered.elapsed() < SOON, "{refused}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    shell.wrote("0 left.").await;
    // Nothing is there twice, each question has its answer, and what it did has its picture.
    let said: Vec<String> = shell
        .items()
        .into_iter()
        .filter_map(|item| match item.what {
            What::Said { text, .. } => Some(text),
            What::Asked { title, reply, .. } => {
                Some(format!("{title} {}", reply.unwrap_or_default()))
            }
            What::Ran { title, icon, .. } if icon == "edit" => Some(title),
            _ => None,
        })
        .collect();
    assert_eq!(
        said,
        [
            "add milk",
            "Added milk",
            "clear",
            "Delete all 1? Yes",
            "Deleted all",
            "add eggs",
            "Added eggs",
            "clear",
            "Delete all 1? No",
            "done eggs",
            "Ticked off eggs"
        ]
    );
}
