// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! One task per session. It follows the holder's output, knows which program is in front, and owns
//! the modules that turn that program into a conversation and a palette.

use super::{AskTicket, Hub};
use crate::agents::{self, Front, Shell};
use crate::hold::{self, Client, Desk, News};
use crate::system::{self, Program};
use crate::term::{Marked, View, key_bytes};
use kr_wire::{
    Ask, AskWhat, Got, Item, PaletteCommand, Session, SessionState, Spot, TermSize, What, When, Why,
};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, sleep_until};

/// How long after new output it looks which program is in front, and saves what it knows.
const LOOK: Duration = Duration::from_millis(80);
const SAVE: Duration = Duration::from_secs(30);

/// What reaches a session's task.
pub enum Mail {
    /// For the program that was in front when the person did this. Another one never gets it.
    ToFront {
        front: u64,
        act: Act,
        done: Done,
    },
    /// The whole output of a run.
    Output {
        item: String,
        done: Done,
    },
    /// What a phone draws when it opens the terminal: an offset, and escape sequences.
    Snapshot(oneshot::Sender<(u64, TermSize, Vec<u8>)>),
    Hook(Hook),
    Close {
        done: Done,
    },
}

pub type Done = oneshot::Sender<Got>;

/// What a person does with the program in front.
pub enum Act {
    Say { text: String, files: Vec<String>, when: When },
    Run { command: String, value: Option<String> },
    Press { keys: Vec<String> },
    MoveCursor { to: Spot },
    Scroll { rows: i32 },
}

/// An agent's hook command (`kr hook <agent>`) passed this on and waits.
pub struct Hook {
    /// "claude", "codex".
    pub agent: String,
    /// The JSON that the agent gave the hook.
    pub event: serde_json::Value,
    /// What the hook prints for the agent. Drop it to print nothing, which means "carry on as if I
    /// weren't here".
    pub reply: oneshot::Sender<serde_json::Value>,
}

/// What the module for the program in front can do to its session.
#[derive(Clone)]
pub struct Cx {
    hub: Arc<Hub>,
    session: String,
    hold: Client,
}

impl Cx {
    pub fn session(&self) -> &str {
        &self.session
    }

    pub fn info(&self) -> Option<Session> {
        self.hub.session(&self.session)
    }

    /// Adds an item to the conversation, or replaces the one with this id where it stands.
    pub fn put(&self, id: impl Into<String>, what: What) {
        self.hub.put(&self.session, Item { id: id.into(), rev: 0, place: 0, at: now(), what });
    }

    pub fn state(&self, state: SessionState) {
        self.hub.update(&self.session, |session| session.state = state);
    }

    /// One line about what it is doing now.
    pub fn line(&self, line: impl Into<String>) {
        let line = line.into();
        self.hub.update(&self.session, |session| session.line = line);
    }

    pub fn commands(&self, commands: Vec<PaletteCommand>) {
        self.hub.update(&self.session, |session| session.commands = commands);
    }

    pub fn can_queue(&self, can_queue: bool) {
        self.hub.update(&self.session, |session| session.can_queue = can_queue);
    }

    /// Asks the person. `id` must never have been used before.
    pub fn ask(&self, id: impl Into<String>, app_name: &str, what: AskWhat) -> AskTicket {
        let info = self.info();
        self.hub.ask(Ask {
            id: id.into(),
            session: self.session.clone(),
            app: info.as_ref().and_then(|info| info.app.clone()).unwrap_or_default(),
            app_name: app_name.to_owned(),
            folder: info.map(|info| info.folder).unwrap_or_default(),
            since: now(),
            what,
        })
    }

    /// Types these bytes into the terminal, once.
    pub async fn type_in(&self, bytes: &[u8]) -> Result<(), hold::Closed> {
        self.hold.type_in(bytes).await
    }

    /// Pastes text into the terminal, so that line breaks in it don't submit it.
    pub async fn paste(&self, text: &str) -> Result<(), hold::Closed> {
        self.type_in(format!("\x1b[200~{text}\x1b[201~").as_bytes()).await
    }
}

/// Follows one session until it ends.
pub struct Task {
    cx: Cx,
    news: mpsc::Receiver<News>,
    mail: mpsc::Receiver<Mail>,
    view: View,
    size: TermSize,
    desk: Desk,
    /// The shell is always there. Programs come in front of it and go.
    shell: Front,
    over: Option<Front>,
    program: Option<Program>,
    /// Goes up with every change of the program in front.
    number: u64,
    look: Option<Instant>,
    save: Option<Instant>,
}

impl Task {
    pub fn new(
        cx: Cx,
        news: mpsc::Receiver<News>,
        mail: mpsc::Receiver<Mail>,
        view: View,
        size: TermSize,
        shell: Shell,
    ) -> Task {
        Task {
            cx,
            news,
            mail,
            view,
            size,
            desk: Desk::default(),
            shell: Front::Shell(shell),
            over: None,
            program: None,
            number: 1,
            look: Some(Instant::now()),
            save: None,
        }
    }

    pub async fn run(mut self) {
        loop {
            tokio::select! {
                news = self.news.recv() => match news {
                    Some(News::Output { offset, bytes }) => self.output(offset, &bytes).await,
                    Some(News::Size(size)) => self.resized(size),
                    Some(News::Desk(desk)) => self.at_the_desk(desk),
                    Some(News::Typed(_)) => {}
                    Some(News::Ended) | None => break,
                },
                mail = self.mail.recv() => match mail {
                    Some(mail) => self.mail(mail).await,
                    None => break,
                },
                () = at(self.look) => {
                    self.look = None;
                    self.look_in_front().await;
                }
                () = at(self.save) => {
                    self.save = None;
                    self.save().await;
                }
            }
        }
        self.cx.hub.ended(&self.cx.session);
    }

    fn front(&mut self) -> &mut Front {
        self.over.as_mut().unwrap_or(&mut self.shell)
    }

    async fn output(&mut self, offset: u64, bytes: &[u8]) {
        let marks = self.view.output(bytes);
        // The shell needs its own marks even when a program is in front of it.
        if let Some(over) = &mut self.over {
            over.output(&self.cx, &self.view, offset, bytes, &marks);
            if !marks.is_empty() {
                self.shell.output(&self.cx, &self.view, offset, &[], &marks);
            }
        } else {
            self.shell.output(&self.cx, &self.view, offset, bytes, &marks);
        }
        self.place(&marks);
        let replies = self.view.replies();
        if !self.desk.window && !replies.is_empty() {
            let _ = self.cx.type_in(&replies).await;
        }
        let now = Instant::now();
        self.look.get_or_insert(now + LOOK);
        self.save.get_or_insert(now + SAVE);
    }

    /// The folder and the title, for the list of sessions.
    fn place(&mut self, marks: &[Marked]) {
        use crate::term::Mark;
        for marked in marks {
            if let Mark::Folder(folder) = &marked.mark {
                self.cx.hub.update(&self.cx.session, |session| session.folder.clone_from(folder));
            }
        }
    }

    fn resized(&mut self, size: TermSize) {
        self.size = size;
        self.view.size(size);
        self.cx.hub.update(&self.cx.session, |session| session.size = size);
    }

    fn at_the_desk(&mut self, desk: Desk) {
        self.desk = desk;
        self.cx.hub.update(&self.cx.session, |session| session.window = desk.window);
    }

    async fn look_in_front(&mut self) {
        let Ok(info) = self.cx.hold.info().await else { return };
        let program = system::program(info.front).filter(|program| program.pid != info.shell);
        if program == self.program {
            return;
        }
        self.over = program.as_ref().and_then(|program| agents::for_program(&self.cx, program));
        self.program = program;
        self.number += 1;
        let number = self.number;
        let app = self.program.as_ref().and_then(agents::apps::known).map(|app| app.id.to_owned());
        self.cx.hub.update(&self.cx.session, |session| {
            session.app = app;
            session.front = number;
        });
    }

    /// Leaves what the next main process needs with the session.
    async fn save(&mut self) {
        let _ = self.cx.hold.stash("view", self.view.snapshot()).await;
        if let Some(blob) = self.shell.stash() {
            let _ = self.cx.hold.stash("shell", blob).await;
        }
        if let Some(blob) = self.over.as_ref().and_then(Front::stash) {
            let _ = self.cx.hold.stash("over", blob).await;
        }
    }

    async fn mail(&mut self, mail: Mail) {
        let cx = self.cx.clone();
        // Whoever asked may be gone, and that is fine.
        match mail {
            Mail::ToFront { front, act, done } => {
                let _ = done.send(self.act(front, act).await);
            }
            Mail::Output { item, done } => {
                let _ = done.send(self.front().full_output(&cx, &item).await);
            }
            Mail::Snapshot(done) => {
                let _ = done.send((self.view.offset(), self.size, self.view.snapshot()));
            }
            Mail::Hook(hook) => {
                // A hook can be faster than our look at the program in front.
                self.look_in_front().await;
                self.front().hook(&cx, hook).await;
            }
            Mail::Close { done } => {
                let got = match self.cx.hold.close().await {
                    Ok(()) | Err(hold::Closed) => Got::Done,
                };
                let _ = done.send(got);
            }
        }
    }

    async fn act(&mut self, front: u64, act: Act) -> Got {
        if front != self.number {
            return agents::no(Why::NotNow, "Another program is in front now.");
        }
        let cx = self.cx.clone();
        let module = self.over.as_mut().unwrap_or(&mut self.shell);
        match act {
            Act::Say { text, files, when } => module.say(&cx, &text, &files, when).await,
            Act::Run { command, value } => module.run(&cx, &command, value.as_deref()).await,
            Act::MoveCursor { to } => module.move_cursor(&cx, &self.view, to).await,
            Act::Scroll { rows } => module.scroll(&cx, &self.view, rows).await,
            Act::Press { keys } => self.press(&keys).await,
        }
    }

    async fn press(&mut self, keys: &[String]) -> Got {
        let mut bytes = Vec::new();
        for key in keys {
            match key_bytes(key, self.view.app_cursor()) {
                Some(key) => bytes.extend(key),
                None => return agents::no(Why::Unsupported, "This key isn't known here."),
            }
        }
        match self.cx.type_in(&bytes).await {
            Ok(()) => Got::Done,
            Err(hold::Closed) => agents::no(Why::Gone, "This session has ended."),
        }
    }
}

async fn at(when: Option<Instant>) {
    match when {
        Some(when) => sleep_until(when).await,
        None => std::future::pending().await,
    }
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis() as u64)
}
