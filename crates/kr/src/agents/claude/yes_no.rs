// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! The questions with a yes and a no that no hook reports: whether to trust a folder, which Claude
//! Code asks before it starts, and whether auto mode is to be the default. They can be answered
//! from a phone: the keys go to the dialog while it is in front.

use super::Screen;
use super::screen::{self, AUTO, TRUST_ALL, YesNo};
use crate::hub::{AskTicket, Cx};
use crate::system;
use kr_wire::{Answer, AskWhat, Choice, Question, What};
use std::path::Path;
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::{Instant, sleep};

/// This much of an answer tells it from the other one.
const START: usize = 10;
/// How long the screen may take to follow a key.
const FOLLOWS: Duration = Duration::from_secs(3);

/// Puts the question on the phone and in the conversation. Sending on the returned end says that
/// it was answered at the terminal.
pub fn ask(
    cx: &Cx,
    screen: &Screen,
    pid: u32,
    asks: &'static YesNo,
    id: String,
) -> oneshot::Sender<()> {
    let rows = screen.rows();
    let (title, beside) = if *asks == AUTO {
        ("Make auto mode your default permission mode?".to_owned(), screen::auto_facts(&rows))
    } else {
        let whole = screen::repository(&rows).filter(|_| *asks == TRUST_ALL);
        let whole = whole.map(|path| format!("the repository {path}"));
        let place = whole.unwrap_or_else(|| named(system::folder_of(pid).as_deref()));
        (format!("Do you trust the files in {place}?"), screen::trust_facts(&rows))
    };
    let item = format!("ask:{id}");
    let line =
        What::Asked { ask: id.clone(), title: title.clone(), detail: String::new(), reply: None };
    cx.put(item.clone(), line);
    let ticket = cx.ask(id.clone(), "Claude Code", question(format!("{title}{beside}"), asks));
    let (settle, settled) = oneshot::channel();
    let asked = Asked { id, item, title };
    let dialog = Dialog { cx: cx.clone(), screen: screen.clone(), pid, asks };
    tokio::spawn(wait(ticket, settled, dialog, asked));
    settle
}

/// The dialog that asks, in the Claude Code that shows it.
struct Dialog {
    cx: Cx,
    screen: Screen,
    pid: u32,
    asks: &'static YesNo,
}

struct Asked {
    id: String,
    item: String,
    title: String,
}

fn named(folder: Option<&Path>) -> String {
    match folder {
        Some(folder) if std::env::home_dir().as_deref() == Some(folder) => {
            "your home folder".to_owned()
        }
        Some(folder) => folder.display().to_string(),
        None => "this folder".to_owned(),
    }
}

fn question(text: String, asks: &YesNo) -> AskWhat {
    let choice = |id: &str, name: &str| Choice {
        id: id.to_owned(),
        name: name.to_owned(),
        detail: String::new(),
    };
    let question = Question {
        id: "yes-no".to_owned(),
        text,
        choices: vec![choice("yes", asks.yes), choice("no", asks.no)],
        many: false,
        free: false,
        secret: false,
    };
    AskWhat::Question { questions: vec![question] }
}

/// Whether the answer is yes, if it is one of the two.
fn wanted(answer: &Answer) -> Option<bool> {
    match answer {
        Answer::Allow { .. } => Some(true),
        Answer::Deny { .. } => Some(false),
        Answer::Replies { replies } => match replies.first()?.choices.first()?.as_str() {
            "yes" => Some(true),
            "no" => Some(false),
            _ => None,
        },
        Answer::Key { .. } | Answer::Unknown => None,
    }
}

async fn wait(
    mut ticket: AskTicket,
    // Kept to the end: once it is gone, the watcher knows that this question is over.
    mut settled: oneshot::Receiver<()>,
    dialog: Dialog,
    asked: Asked,
) {
    let Asked { id, item, title } = asked;
    let reply = tokio::select! {
        biased;
        _ = &mut settled => None,
        reply = ticket.reply() => reply,
    };
    let said = match reply {
        None => {
            ticket.answered_here("Answered in Terminal");
            "Answered in Terminal"
        }
        Some(reply) => match wanted(&reply.answer) {
            Some(yes) if dialog.choose(yes).await => {
                reply.taken();
                if yes { dialog.asks.yes } else { dialog.asks.no }
            }
            // Dropping the reply tells the phone that it didn't work.
            _ => "Not answered",
        },
    };
    let reply = Some(said.to_owned());
    dialog.cx.put(item, What::Asked { ask: id, title, detail: String::new(), reply });
}

impl Dialog {
    fn in_front(&self) -> bool {
        self.on(&self.screen.rows())
    }

    fn on(&self, rows: &[String]) -> bool {
        screen::dialog(rows).is_some_and(|dialog| dialog.asks == Some(self.asks))
    }

    /// Moves the cursor to the answer and presses Enter. It presses Enter only while the dialog is
    /// in front and the cursor is seen on that answer. A later Claude Code that draws it otherwise
    /// is left to the person.
    async fn choose(&self, yes: bool) -> bool {
        let words = super::say::packed(if yes { self.asks.yes } else { self.asks.no });
        let arrow: &[u8] = if yes == self.asks.yes_first { b"\x1b[A" } else { b"\x1b[B" };
        // Both from one look. A narrow terminal breaks an answer, and shows its start beside the
        // cursor.
        let cursor = || {
            let rows = self.screen.rows();
            screen::cursor(&rows).filter(|_| self.on(&rows))
        };
        for _ in 0..3 {
            let Some(at) = cursor() else { return false };
            let start = at.trim_start_matches('❯');
            if at.contains(&words) || start.chars().count() >= START && words.starts_with(start) {
                // "No" ends Claude Code, and its screen then stays as it was.
                return self.screen.type_in(&self.cx, b"\r").await.is_ok_and(|typed| typed)
                    && until(|| !self.in_front() || !system::alive(self.pid)).await;
            }
            if !self.screen.type_in(&self.cx, arrow).await.is_ok_and(|typed| typed) {
                return false;
            }
            until(|| cursor().is_some_and(|now| now != at)).await;
        }
        false
    }
}

async fn until(done: impl Fn() -> bool) -> bool {
    let end = Instant::now() + FOLLOWS;
    while !done() {
        if Instant::now() > end {
            return false;
        }
        sleep(Duration::from_millis(50)).await;
    }
    true
}
