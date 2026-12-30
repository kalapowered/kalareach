// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What a plugin says, as phones know it, and back. A plugin has types of its own, so that it
//! depends on nothing of KalaReach and neither side has to change with the other.

use crate::change;
use crate::hub::Queued;
use crate::link;
use kr_plugin_api::talk as api;
use kr_plugin_api::{Did, Message};
use kr_wire::{
    Answer, AskWhat, Choice, DetailIs, Does, Failure, FileRef, Got, PaletteCommand, PickChoice,
    Question, QuestionReply, RunState, SessionState, TodoEntry, TodoState, What, Why,
};
use serde_json::Value;

pub fn what(what: api::What) -> What {
    match what {
        api::What::Said(api::Said { text, files }) => {
            What::Said { text, files: all(files), queued: false, held: false }
        }
        api::What::Wrote { text, writing } => What::Wrote { text, writing },
        api::What::Thought { text } => What::Thought { text },
        api::What::Ran(ran) => What::Ran {
            title: ran.title,
            detail: ran.detail,
            state: match ran.state {
                api::RunState::Running => RunState::Running,
                api::RunState::Good => RunState::Good,
                api::RunState::Failed => RunState::Failed,
                api::RunState::Stopped => RunState::Stopped,
                api::RunState::Unknown => RunState::Unknown,
            },
            output: ran.output,
            more: ran.more,
            exit: ran.exit,
            took: ran.took,
            folder: ran.folder,
            icon: ran.icon,
        },
        api::What::Edited { file: of, created, added, removed, diff } => {
            What::Edited { file: file(of), created, added, removed, diff }
        }
        api::What::File { file: of } => What::File { file: file(of) },
        api::What::Plan { text } => What::Plan { text },
        api::What::Todo { entries } => What::Todo {
            entries: entries
                .into_iter()
                .map(|api::TodoEntry { text, state }| TodoEntry {
                    text,
                    state: match state {
                        api::TodoState::Open => TodoState::Open,
                        api::TodoState::Doing => TodoState::Doing,
                        api::TodoState::Done => TodoState::Done,
                    },
                })
                .collect(),
        },
        api::What::Asked { ask, title, detail, reply } => What::Asked { ask, title, detail, reply },
        api::What::Note { text, bad } => What::Note { text, bad },
    }
}

fn all(files: Vec<api::FileRef>) -> Vec<FileRef> {
    files.into_iter().map(file).collect()
}

/// A plugin names a file by its path, and what else is to say about it is looked up here. One with
/// a size is known already, and one without a path is a picture that is in no file.
fn file(api::FileRef { path, name, size, mime }: api::FileRef) -> FileRef {
    match path.is_empty() || size > 0 {
        true => FileRef { path, name, size, mime },
        false => {
            let known = link::file_ref(&path);
            FileRef { name: if name.is_empty() { known.name } else { name }, ..known }
        }
    }
}

pub fn file_ref(FileRef { path, name, size, mime }: FileRef) -> api::FileRef {
    api::FileRef { path, name, size, mime }
}

pub fn state(state: api::SessionState) -> SessionState {
    match state {
        api::SessionState::Idle => SessionState::Idle,
        api::SessionState::Working { since } => SessionState::Working { since },
        api::SessionState::NeedsYou { since } => SessionState::NeedsYou { since },
        api::SessionState::Finished { at, failed } => SessionState::Finished { at, failed },
    }
}

/// The buttons, under the plugin's name: another plugin's may be called the same.
pub fn commands(plugin: &str, commands: &[api::PaletteCommand]) -> Vec<PaletteCommand> {
    let command = |command: &api::PaletteCommand| PaletteCommand {
        id: format!("{plugin}/{}", command.id),
        name: command.name.clone(),
        hint: command.hint.clone(),
        icon: command.icon.clone(),
        does: match &command.does {
            api::Does::Run => Does::Run,
            api::Does::Pick { choices, now } => {
                Does::Pick { choices: choices.iter().map(pick).collect(), now: now.clone() }
            }
            api::Does::Fill { hint } => Does::Fill { hint: hint.clone() },
        },
        order: command.order,
        used: 0,
        start: false,
    };
    commands.iter().map(command).collect()
}

fn pick(choice: &api::Choice) -> PickChoice {
    let api::Choice { id, name, detail } = choice.clone();
    PickChoice { id, name, detail }
}

/// What it asks, and whether it says itself that something is left out.
pub fn asks(what: api::AskWhat) -> (AskWhat, bool) {
    let choice = |api::Choice { id, name, detail }| Choice { id, name, detail };
    match what {
        api::AskWhat::Permission { title, detail, detail_is, why, diff, always, partly } => {
            let detail_is = match detail_is {
                api::DetailIs::Command => DetailIs::Command,
                api::DetailIs::Paths => DetailIs::Paths,
                api::DetailIs::Text => DetailIs::Text,
                api::DetailIs::Other => DetailIs::Other,
            };
            let always = always.into_iter().map(choice).collect();
            (AskWhat::Permission { title, detail, detail_is, why, diff, always }, partly)
        }
        api::AskWhat::Question { questions } => {
            let question = |question: api::Question| Question {
                id: question.id,
                text: question.text,
                choices: question.choices.into_iter().map(choice).collect(),
                many: question.many,
                free: question.free,
                secret: question.secret,
            };
            (AskWhat::Question { questions: questions.into_iter().map(question).collect() }, false)
        }
        api::AskWhat::InTerminal { text } => {
            let (rows, keys) = (Vec::new(), Vec::new());
            (AskWhat::InTerminal { text, rows, keys, seen: 0 }, false)
        }
    }
}

pub fn changes(files: api::Files) -> change::Files {
    change::Files {
        paths: files.paths,
        every_place: files.edits.iter().any(|edit| edit.every_place),
        more: files.more,
        whole: files.whole,
        deleted: files.deleted,
        unshown: files.unshown,
        names: files.names,
    }
}

/// None for a key, which is for a card on the screen, and for what a newer app may say.
pub fn answer(answer: &Answer) -> Option<api::Answer> {
    Some(match answer.clone() {
        Answer::Allow { always } => api::Answer::Allow { always },
        Answer::Deny { say } => api::Answer::Deny { say },
        Answer::Replies { replies } => {
            let reply = |QuestionReply { question, choices, text }| api::QuestionReply {
                question,
                choices,
                text,
            };
            api::Answer::Replies { replies: replies.into_iter().map(reply).collect() }
        }
        Answer::Key { .. } | Answer::Unknown => return None,
    })
}

pub fn got(did: Did) -> Got {
    let (why, text) = match did {
        Did::Done | Did::Plain => return Got::Done,
        Did::Text { text } => return Got::Text { text },
        Did::Unsure { text } => (Why::Unsure, text),
        Did::No { why, text } => (
            match why {
                api::Why::Gone => Why::Gone,
                api::Why::NotNow => Why::NotNow,
                api::Why::Held => Why::Held,
                api::Why::Unsupported => Why::Unsupported,
                api::Why::NothingThere => Why::NothingThere,
                api::Why::TooBig => Why::TooBig,
                api::Why::Other => Why::Other,
            },
            text,
        ),
    };
    Got::No { failure: Failure { why, text } }
}

/// What it sends its program is the plugin's own business, and comes back as it was. It is kept as
/// JSON where that says the same again, as it was before plugins, so that a message that waits goes
/// out also when an update is taken back.
pub fn queued(Message { conversation, said, send }: Message) -> Queued {
    let files = all(said.files);
    let same = |json: &Value| serde_json::to_string(json).is_ok_and(|again| again == send);
    let send = match serde_json::from_str(&send) {
        Ok(json @ (Value::Object(_) | Value::Array(_))) if same(&json) => json,
        _ => Value::String(send),
    };
    Queued { conversation, text: said.text, files, send, ..Queued::default() }
}

pub fn message(Queued { conversation, text, files, send, .. }: Queued) -> Message {
    let said = api::Said { text, files: files.into_iter().map(file_ref).collect() };
    let send = match send {
        Value::String(text) => text,
        json => json.to_string(),
    };
    Message { conversation, said, send }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_plugin_sends_comes_back_as_it_was() {
        for send in ["", "words", "[ 1, 2 ]", "[1,2]", r#"{"b":1,"a":[1.0]}"#, "[1e2]", "\"a\""] {
            let message = Message { send: send.to_owned(), ..Message::default() };
            let kept = serde_json::to_string(&queued(message)).unwrap();
            let back: Queued = serde_json::from_str(&kept).unwrap();
            assert_eq!(super::message(back).send, send);
        }
        // As a version from before plugins reads it.
        let message = Message { send: r#"{"a":1}"#.to_owned(), ..Message::default() };
        assert_eq!(queued(message).send["a"], 1);
    }
}
