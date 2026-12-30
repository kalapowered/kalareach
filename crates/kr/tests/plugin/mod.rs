// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! A program whose plugin is a WebAssembly module: the example of the SDK, in a real session.

use super::*;
use std::process::Command;

/// Builds the example and puts it where a person's own plugins are.
fn small(home: &Path) {
    let plugins = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins");
    let target = Path::new(env!("CARGO_TARGET_TMPDIR")).join("plugins");
    let build = Command::new(env!("CARGO"))
        .args(["build", "--release", "--locked", "-p", "kr-plugin", "--example", "small"])
        .args(["--target", "wasm32-unknown-unknown", "--target-dir"])
        .arg(&target)
        .current_dir(plugins)
        .status();
    assert!(build.unwrap().success());
    let own = home.join(".kalareach/plugins");
    std::fs::create_dir_all(&own).unwrap();
    let module = target.join("wasm32-unknown-unknown/release/examples/small.wasm");
    std::fs::copy(module, own.join("small.wasm")).unwrap();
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
    shell.start_program(&format!("KR={kr} ./small")).await;
    shell.kind(SessionKind::Agent).await;

    // Words, and what came back.
    shell.say("good morning", Vec::new());
    shell.wrote("you said good morning").await;
    assert!(shell.items().iter().any(|item| matches!(
        &item.what,
        What::Said { text, queued: false, .. } if text == "good morning"
    )));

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

    // Stop is Esc here, and the program goes on.
    shell.say("wait", Vec::new());
    wait("work", || matches!(shell.now().state, SessionState::Working { .. }).then_some(())).await;
    let (id, session, front) = (&shell.machine, &shell.session, shell.now().front);
    let stop = shell.core.run(id.clone(), session.clone(), front, "small/stop".to_owned(), None);
    stop.await.expect("stopped");
    shell.wrote("stopped by b'\\x1b'").await;

    // The main process is started again, and so is the module.
    machine.restart();
    shell.say("still there", Vec::new());
    shell.wrote("you said still there").await;
}
