// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! OpenCode's permissions and questions as asks, and the person's answers as what its API takes.

use crate::change::{Files, resolved};
use kr_wire::{Answer, AskWhat, Choice, Question, QuestionReply};
use serde_json::{Map, Number, Value, json};

/// What a request wants, which says how to answer it.
pub enum Wanted {
    /// A yes or no, about changes to these files if it is about changes.
    Permission(Files),
    /// The keys of a question and the type of each.
    Form(Vec<(String, String)>),
    /// Something that only the terminal can answer.
    Terminal,
}

/// An answer on its way to OpenCode.
pub enum Send {
    /// The decision, and what the person said with it.
    Permission(Value, Option<String>),
    Form(Value),
    /// The question is dismissed, and these words go to the agent instead.
    Dismiss(Option<String>),
}

/// `folder` is where the conversation works, from which OpenCode names the files inside it.
pub fn permission(asked: &Value, folder: &str) -> (AskWhat, Wanted) {
    let action = asked["action"].as_str().unwrap_or_default();
    let title = match action {
        "shell" => "Run a command",
        "edit" => "Change a file",
        "read" => "Read a file",
        "webfetch" => "Open a web page",
        "websearch" => "Search the web",
        "external_directory" => "Use another folder",
        "doom_loop" => "Keep trying the same step",
        "subagent" | "task" => "Start a helper",
        _ => "",
    };
    let title = match title {
        "" => format!("Use {action}"),
        title => title.to_owned(),
    };
    let list = |key: &str| -> Vec<&str> {
        asked[key].as_array().into_iter().flatten().filter_map(Value::as_str).collect()
    };
    // All of it: the hub cuts what is too long, and says so beside Allow.
    let files = asked["metadata"]["files"].as_array().into_iter().flatten();
    let diff: String = files.clone().filter_map(|file| file["patch"].as_str()).collect();
    let mut changes = Files::default();
    let mut shown = list("resources").join("\n");
    if action == "edit" {
        let full = |path: &str| resolved(path, folder);
        let resources: Vec<String> = list("resources").into_iter().map(full).collect();
        let patched = files.clone().filter(|file| file["patch"].as_str().is_some());
        let patched: Vec<String> =
            patched.filter_map(|file| file["file"].as_str()).map(full).collect();
        // A file that changes without a patch, such as one that moves, is in none of the lines.
        changes.unshown =
            !patched.is_empty() && resources.iter().any(|path| !patched.contains(path));
        let named = files.filter_map(|file| file["file"].as_str()).map(full);
        changes.paths = resources.into_iter().chain(named).collect();
        changes.paths.sort();
        changes.paths.dedup();
        // A change that we can't place has to be seen.
        changes.more = changes.paths.is_empty();
        shown = changes.paths.join("\n");
    }
    let save = list("save");
    let always = match save.as_slice() {
        [] => Vec::new(),
        save => {
            let name = match save {
                ["*"] => "Always allow".to_owned(),
                save => format!("Always allow {}", save.join(", ")),
            };
            vec![Choice { id: "always".into(), name, detail: String::new() }]
        }
    };
    let what = AskWhat::Permission {
        title,
        detail: shown,
        why: asked["message"].as_str().map(str::to_owned),
        diff: (!diff.is_empty()).then_some(diff),
        always,
    };
    (what, Wanted::Permission(changes))
}

/// A form, which OpenCode's question tool and connected tool servers ask with.
pub fn form(form: &Value) -> (AskWhat, Wanted) {
    let mut questions = Vec::new();
    let mut keys = Vec::new();
    let terminal = || {
        let text = "OpenCode is asking something that only the terminal can answer.".to_owned();
        (AskWhat::in_terminal(text), Wanted::Terminal)
    };
    for field in form["fields"].as_array().into_iter().flatten() {
        let (Some(key), Some(kind)) = (field["key"].as_str(), field["type"].as_str()) else {
            return terminal();
        };
        if field["hidden"] == true {
            continue;
        }
        let options = field["options"].as_array().into_iter().flatten();
        let mut choices: Vec<Choice> = options
            .filter_map(|option| {
                let id = option["value"].as_str()?.to_owned();
                let name = option["label"].as_str().unwrap_or(&id).to_owned();
                let detail = option["description"].as_str().unwrap_or_default().to_owned();
                Some(Choice { id, name, detail })
            })
            .collect();
        match kind {
            "boolean" => {
                choices = ["true", "false"]
                    .iter()
                    .zip(["Yes", "No"])
                    .map(|(id, name)| Choice {
                        id: (*id).into(),
                        name: name.into(),
                        detail: String::new(),
                    })
                    .collect();
            }
            "string" | "multiselect" | "number" | "integer" => {}
            _ => return terminal(),
        }
        let text = ["description", "title"].iter().find_map(|name| field[name].as_str());
        let free = field["custom"] == true || choices.is_empty();
        questions.push(Question {
            id: key.to_owned(),
            text: text.unwrap_or(key).to_owned(),
            choices,
            many: kind == "multiselect",
            free,
            secret: false,
        });
        keys.push((key.to_owned(), kind.to_owned()));
    }
    if questions.is_empty() {
        return terminal();
    }
    (AskWhat::Question { questions }, Wanted::Form(keys))
}

/// The person's answer for OpenCode, if it is an answer to this kind of ask.
pub fn reply(wanted: &Wanted, answer: &Answer) -> Option<Send> {
    match (wanted, answer) {
        (Wanted::Permission(_), Answer::Allow { always }) => {
            let decision = if always.is_some() { "always" } else { "once" };
            Some(Send::Permission(json!({ "decision": decision }), None))
        }
        // Not as the reply's own `message`, which OpenCode 2.0 drops.
        (Wanted::Permission(_), Answer::Deny { say }) => {
            Some(Send::Permission(json!({ "decision": "reject" }), said(say)))
        }
        (Wanted::Form(keys), Answer::Replies { replies }) => {
            let mut answer = Map::new();
            for (key, kind) in keys {
                if let Some(value) =
                    replies.iter().find(|r| &r.question == key).and_then(|r| value(kind, r))
                {
                    answer.insert(key.clone(), value);
                }
            }
            Some(Send::Form(json!({ "answer": answer })))
        }
        (Wanted::Form(_), Answer::Deny { say }) => Some(Send::Dismiss(said(say))),
        _ => None,
    }
}

fn said(say: &Option<String>) -> Option<String> {
    say.as_deref().map(str::trim).filter(|say| !say.is_empty()).map(str::to_owned)
}

fn value(kind: &str, reply: &QuestionReply) -> Option<Value> {
    let typed = reply.text.as_deref().map(str::trim).filter(|text| !text.is_empty());
    let first = typed.or_else(|| reply.choices.first().map(String::as_str));
    match kind {
        "multiselect" => {
            let picked = reply.choices.iter().map(String::as_str).chain(typed);
            Some(picked.map(Value::from).collect::<Vec<_>>().into())
        }
        "boolean" => first.map(|word| Value::Bool(word == "true")),
        "integer" => first?.parse::<i64>().ok().map(Value::from),
        "number" => Number::from_f64(first?.parse().ok()?).map(Value::Number),
        _ => first.map(Value::from),
    }
}

/// An answer that OpenCode has, in words.
pub fn words(decision_or_answer: &Value) -> String {
    match decision_or_answer {
        Value::String(decision) => match decision.as_str() {
            "once" => "Allowed".into(),
            "always" => "Always allowed".into(),
            "reject" => "Denied".into(),
            other => other.to_owned(),
        },
        Value::Object(answers) => {
            let words = answers.values().map(|value| match value {
                Value::String(word) => word.clone(),
                Value::Array(words) => {
                    words.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")
                }
                Value::Bool(true) => "Yes".into(),
                Value::Bool(false) => "No".into(),
                other => other.to_string(),
            });
            words.collect::<Vec<_>>().join("; ")
        }
        _ => "Answered".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The form that OpenCode 2.0.11 made for a question with two choices.
    #[test]
    fn answers_a_question_in_its_own_keys() {
        let asked = json!({ "title": "Questions", "fields": [{ "key": "q0", "title": "Fruit choice",
            "description": "Which fruit do you want?", "type": "string", "custom": true,
            "options": [{ "value": "Apple", "label": "Apple" }, { "value": "Pear", "label": "Pear" }] }] });
        let (what, wanted) = form(&asked);
        let AskWhat::Question { questions } = what else { panic!("{what:?}") };
        assert_eq!(questions[0].text, "Which fruit do you want?");
        assert!(questions[0].free && !questions[0].many);
        let replies =
            vec![QuestionReply { question: "q0".into(), choices: vec!["Pear".into()], text: None }];
        let Some(Send::Form(body)) = reply(&wanted, &Answer::Replies { replies }) else {
            panic!("no answer")
        };
        assert_eq!(body, json!({ "answer": { "q0": "Pear" } }));
        assert_eq!(words(&body["answer"]), "Pear");
    }

    #[test]
    fn says_which_files_an_edit_would_change() {
        let patch = "--- a.txt\n+++ a.txt\n@@ -1 +1 @@\n-a\n+b\n";
        let asked = json!({ "action": "edit", "resources": ["a.txt"],
            "metadata": { "files": [{ "file": "a.txt", "patch": patch }] } });
        let folder = std::env::temp_dir().display().to_string();
        let (_, Wanted::Permission(files)) = permission(&asked, &folder) else { panic!() };
        assert_eq!(files.paths, [resolved("a.txt", &folder)]);
    }

    #[test]
    fn asks_for_a_permission_with_what_it_would_remember() {
        let asked = json!({ "action": "shell", "resources": ["touch b.txt"], "save": ["touch *"] });
        let (AskWhat::Permission { title, detail, always, .. }, wanted) = permission(&asked, "")
        else {
            panic!("not a permission")
        };
        assert_eq!((title.as_str(), detail.as_str()), ("Run a command", "touch b.txt"));
        assert_eq!(always[0].name, "Always allow touch *");
        let deny = Answer::Deny { say: Some("No".into()) };
        let Some(Send::Permission(body, say)) = reply(&wanted, &deny) else { panic!("no answer") };
        assert_eq!(body, json!({ "decision": "reject" }));
        assert_eq!(say.as_deref(), Some("No"));
    }
}
