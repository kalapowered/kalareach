// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A phone that looks at a session whose holder doesn't answer when the main process starts, as on
//! a computer that has just woken up.

use super::*;
use kr_hold::Conn;

fn holder(machine: &Machine, session: &str) -> i32 {
    let socket = machine.home.join(".kalareach/run/s").join(session);
    Conn::connect(&socket, "test", false).unwrap().info().unwrap().holder.cast_signed()
}

fn signal(process: i32, signal: i32) {
    // SAFETY: a signal to a process that this test started.
    assert_eq!(unsafe { libc::kill(process, signal) }, 0);
}

/// Its messages stay, what is sent meanwhile is refused with a word why, and it goes on where it
/// was as soon as the holder answers.
async fn stays_for(seconds: u64) {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.run("echo before").await;
    let holder = holder(&machine, &shell.session);
    *shell.phone.refused.lock().unwrap() = Some(Vec::new());

    let mut stopped = Instant::now();
    machine.restart_after(|_| {
        stopped = Instant::now();
        signal(holder, libc::SIGSTOP);
    });
    wait("the phone hears of it", || (shell.now().state == SessionState::Unknown).then_some(()))
        .await;
    assert!(stopped.elapsed() < Duration::from_secs(7), "{:?}", stopped.elapsed());
    shell.say("echo meanwhile", Vec::new());
    let refusal = || shell.phone.refused.lock().unwrap().as_ref()?.first().cloned();
    let (said, why) = wait("the refusal", refusal).await;
    assert_eq!(why, "This session doesn't answer yet. Try again in a moment.");
    tokio::time::sleep(Duration::from_secs(seconds).saturating_sub(stopped.elapsed())).await;
    signal(holder, libc::SIGCONT);
    let since = Instant::now();
    shell.prompt().await;
    assert!(since.elapsed() < Duration::from_secs(5), "{:?}", since.elapsed());

    assert_eq!(shell.run("echo after").await.output.trim(), "after");
    let ran = |name: &str| {
        let is = |item: &Item| matches!(&item.what, What::Ran { title, .. } if title == name);
        shell.items().iter().filter(|item| is(item)).count()
    };
    assert_eq!([ran("echo before"), ran("echo meanwhile"), ran("echo after")], [1, 0, 1]);
    assert_eq!(*shell.phone.failed.lock().unwrap(), 1, "the message is still there");
    assert!(!*shell.phone.ended.lock().unwrap());
    // Sent again while the phone still shows a command, it keeps its old number and is refused.
    shell.over("echo after").await;
    talk.retry(said, shell.now().front);
    assert_eq!(shell.done("echo meanwhile").await.output.trim(), "meanwhile");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_whose_holder_is_slow_stays_on_the_phone() {
    stays_for(8).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_whose_holder_hangs_for_long_stays_on_the_phone() {
    stays_for(30).await;
}

/// A phone that has heard that a question is over rings no more for its name. So over a restart it
/// hears that of none that still waits, and where it had to, the question comes back as a new one.
#[tokio::test(flavor = "multi_thread")]
async fn a_question_that_still_waits_over_a_restart_can_ring_again() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    let holder = holder(&machine, &shell.session);
    let line = "bash -c 'read -p \"Name it: \" name; echo got-$name'";
    shell.say(line, Vec::new());
    let first = shell.carded("Name it:").await;
    machine.restart();
    tokio::time::sleep(Duration::from_secs(12)).await;
    assert_eq!(shell.carded("Name it:").await.ask, first.ask);
    assert_eq!(*shell.phone.gone.lock().unwrap(), [""; 0]);

    machine.restart_after(|_| signal(holder, libc::SIGSTOP));
    let gone = || shell.phone.gone.lock().unwrap().first().cloned();
    assert_eq!(wait("the phone takes it for over", gone).await, first.ask);
    signal(holder, libc::SIGCONT);
    let second = shell.carded("Name it:").await;
    assert_ne!(second.ask, first.ask);
    // It keeps that name.
    machine.restart();
    tokio::time::sleep(Duration::from_secs(12)).await;
    assert_eq!(shell.carded("Name it:").await.ask, second.ask);
    // Also over one that no phone sees, however long its holder takes.
    shell.core.active(false);
    tokio::time::sleep(Duration::from_secs(1)).await;
    machine.restart_after(|_| signal(holder, libc::SIGSTOP));
    tokio::time::sleep(Duration::from_secs(8)).await;
    signal(holder, libc::SIGCONT);
    tokio::time::sleep(Duration::from_secs(4)).await;
    shell.core.active(true);
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(shell.carded("Name it:").await.ask, second.ask);
    assert_eq!(*shell.phone.gone.lock().unwrap(), [first.ask]);
    shell.say("kala", Vec::new());
    assert!(shell.done(line).await.output.contains("got-kala"));
}

/// One that never answers and is gone in the end is closed for the phone too, and only then.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_whose_holder_dies_without_an_answer_ends() {
    let mut machine = Machine::start();
    start_files(&machine.home);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    shell.run("echo before").await;
    let holder = holder(&machine, &shell.session);
    machine.restart_after(|_| signal(holder, libc::SIGSTOP));
    wait("the phone hears of it", || (shell.now().state == SessionState::Unknown).then_some(()))
        .await;
    assert!(!*shell.phone.ended.lock().unwrap());
    signal(holder, libc::SIGKILL);
    wait("its end", || shell.phone.ended.lock().unwrap().then_some(())).await;
}
