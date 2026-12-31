// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Names as people have them: a home folder with a space and umlauts in it, and folders and files
//! with signs that a shell reads.

use super::*;
use machine::kr;

const HOME: &str = "Jörg Müller";
const FOLDER: &str = "it's a café & more $1 (2) [x]";
const TO_FOLDER: &str = r"cd 'it'\''s a café & more $1 (2) [x]'";

/// A home folder with such a name, gone with the test.
struct Place(PathBuf);

impl Drop for Place {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Shell {
    async fn stands_in(&self, folder: &str) {
        wait(&format!("the folder {folder}"), || (self.now().folder == folder).then_some(())).await;
    }

    /// The folder that a new row of this command says.
    fn folder_of(&self, line: &str) -> Option<String> {
        self.items().into_iter().rev().find_map(|item| match item.what {
            What::Ran { title, folder, .. } if title == line => folder,
            _ => None,
        })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn names_as_people_have_them() {
    let place = Place(PathBuf::from(format!("/tmp/kr-names-{}", std::process::id())));
    let home = place.0.join(HOME);
    let folder = home.join("work").join(FOLDER);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::create_dir_all(home.join("two words")).unwrap();
    std::fs::write(home.join("two words/Grüße 1.txt"), "read by its alias\n").unwrap();
    let mut machine = Machine::run(home.clone(), kr(&home));
    let alias = format!("alias reads='cat \"{}/two words/Grüße 1.txt\"'", home.display());
    start_with(&home, &alias, &alias, &alias);
    let (shell, _talk, _watch) = start(&mut machine).await;
    shell.prompt().await;
    let at = folder.to_str().unwrap();

    // A command there, with its row, its output and its folder.
    shell.run(TO_FOLDER).await;
    shell.stands_in(at).await;
    let done = shell.run("pwd > 'where i am'; echo café").await;
    assert_eq!((done.state, done.output.trim()), (RunState::Good, "café"));
    assert_eq!(shell.folder_of("pwd > 'where i am'; echo café").as_deref(), Some(at));
    assert_eq!(std::fs::read_to_string(folder.join("where i am")).unwrap().trim_end(), at);
    // An alias, by its button.
    shell.button("alias/reads", None).await;
    assert_eq!(shell.done("reads").await.output.trim(), "read by its alias");
    shell.back().await;
    // The button that goes to a folder, and the list for a new session.
    shell.run("cd ..").await;
    shell.stands_in(home.join("work").to_str().unwrap()).await;
    shell.button("shell/folder", Some(at)).await;
    shell.stands_in(at).await;
    // Its row and the list have the names as people read them.
    let line = format!("cd '{}'", at.replace('\'', r"'\''"));
    shell.done(&line).await;
    let start = |detail: &str| line.starts_with(detail.trim_end_matches('…'));
    wait("the line in the list", || {
        let detail = shell.now().detail;
        (detail.contains(HOME) && start(&detail)).then_some(())
    })
    .await;
    // It is noted a moment after the prompt.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let offered = shell.core.folders(shell.machine.clone(), String::new()).await.expect("folders");
    assert!(offered.iter().any(|one| one == at), "{offered:?}");
    let like = format!("{}/work/it's a c", home.display());
    let offered = shell.core.folders(shell.machine.clone(), like).await.expect("folders");
    assert_eq!(offered, [at]);

    // A file from the phone, by its name in brackets. Nothing of it is changed.
    let bytes: Vec<u8> = (0..=255).collect();
    let (photo, name) = (home.join("photo"), "Foto 1 (über) 'neu'.png");
    std::fs::write(&photo, &bytes).unwrap();
    let file = shell.upload(&photo, name).await;
    assert_eq!(file.file.name, name);
    shell.say(&format!("cp [{name}] ."), vec![file]);
    let copied = || std::fs::read(folder.join(name)).ok().filter(|copy| copy.len() == bytes.len());
    assert_eq!(wait("the copy", copied).await, bytes);
    shell.back().await;
    // And back to the phone.
    let there = folder.join(name).to_string_lossy().into_owned();
    let core = &shell.core;
    let here = core.download(shell.machine.clone(), there, shell.phone.clone()).await;
    assert_eq!(std::fs::read(here.expect("downloaded")).unwrap(), bytes);

    // An editor with such a file, and a second one that comes from the phone.
    let note = |n| format!("Notiz {n} (über) 'neu' $1.txt");
    for (n, says) in [(1, "first note\n"), (2, "second note\n")] {
        std::fs::write(folder.join(note(n)), says).unwrap();
    }
    shell.start_program(r"nano 'Notiz 1 (über) '\''neu'\'' $1.txt'").await;
    shell.shows("first note").await;
    shell.offers("nano/save").await;
    shell.say("typed ", Vec::new());
    shell.shows("typed first note").await;
    shell.button("nano/save", None).await;
    // The file is there a moment before the editor calls it saved, and with changes a Mac's leaves it
    // only after a question.
    let screen = &shell.phone.screen;
    let wrote = || screen.lock().unwrap().as_ref()?.status.contains("Wrote").then_some(());
    let saved = async |file: &Path, says: &str| {
        wait(says, || std::fs::read_to_string(file).ok().filter(|text| text == says)).await;
        wait("the editor to say so", wrote).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
    };
    saved(&folder.join(note(1)), "typed first note\n").await;
    let file = shell.upload(&folder.join(note(2)), &note(2)).await;
    let (named, there) = (file.file.name.clone(), PathBuf::from(&file.file.path));
    shell.say(&format!("[{named}] also "), vec![file]);
    shell.shows("also second note").await;
    shell.button("nano/save", None).await;
    saved(&there, "also second note\n").await;
    // Each open file is left on its own.
    for _ in 0..2 {
        if shell.now().app.as_deref() == Some("nano") {
            shell.button("nano/exit", None).await;
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
    shell.prompt().await;

    // A new session there.
    let start = |folder: &str| {
        shell.core.start(shell.machine.clone(), None, Some(folder.to_owned()), false)
    };
    let second = start(at).await.expect("started");
    machine.sessions.push(second.clone());
    let other = Arc::new(Phone::default());
    let _second = shell.core.watch_conversation(shell.machine.clone(), second, other.clone());
    let there = || other.session.lock().unwrap().as_ref().map(|now| now.folder.clone());
    wait("the second one's folder", || there().filter(|folder| folder == at)).await;

    // A main process that is killed, and a computer that starts again.
    // The page still shows the session as it was before, and what is said to that one is refused.
    machine.kill_and(|_| *shell.phone.session.lock().unwrap() = None);
    wait("it is back", || shell.phone.session.lock().unwrap().as_ref().map(drop)).await;
    shell.prompt().await;
    shell.stands_in(at).await;
    assert_eq!(shell.run("pwd").await.output.trim(), at);
    machine.kill_and(|home| {
        let root = home.join(".kalareach");
        for socket in std::fs::read_dir(root.join("run/s")).unwrap().flatten() {
            if let Ok(mut holder) = kr_hold::Conn::connect(&socket.path(), "test", false) {
                let _ = holder.close();
            }
        }
        let list = root.join("sessions.json");
        let mut kept: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&list).unwrap()).unwrap();
        kept["boot"] = serde_json::json!("another start");
        std::fs::write(&list, kept.to_string()).unwrap();
    });
    // The one that was used comes back, as a new session in the folder that it had.
    let back = wait("it is back", || {
        let cards = shell.phone.cards.lock().unwrap();
        let mut sessions = cards.first()?.sessions.iter();
        let back = sessions.find(|one| !machine.sessions.contains(&one.id))?;
        (back.folder == at).then(|| back.id.clone())
    })
    .await;
    machine.sessions = vec![back.clone()];
    let phone = Arc::new(Phone::default());
    let (core, id) = (shell.core.clone(), shell.machine.clone());
    let _talk = core.watch_conversation(id.clone(), back.clone(), phone.clone());
    let (keys, name) = (shell.keys.clone(), shell.name.clone());
    let again = Shell { core, keys, phone, machine: id, session: back, name };
    wait("the shell", || again.phone.session.lock().unwrap().as_ref().map(drop)).await;
    again.prompt().await;
    assert_eq!(again.run("pwd").await.output.trim(), at);
}
