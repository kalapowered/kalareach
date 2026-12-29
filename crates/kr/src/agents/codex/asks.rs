// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What Codex waits for a person to decide: its requests as asks, and a person's answers as its
//! replies.

use kr_wire::{Answer, AskWhat, Choice, Question, QuestionReply};
use serde_json::{Map, Value, json};

/// How to write the answer to a request.
pub enum Kind {
    /// A command or network access, with what "don't ask again" would send.
    Command {
        always: Vec<(String, Value)>,
    },
    Files,
    /// More access, as asked for.
    Access {
        permissions: Value,
    },
    Questions,
    /// A tool of some MCP server, with the ways to remember a yes.
    Tool {
        remember: Vec<String>,
    },
    /// Only the terminal can answer it.
    Terminal,
}

/// What to show for a request of the server's. `item` is the item that it is about. Nothing for a
/// request that isn't a person's to answer.
pub fn ask(method: &str, params: &Value, item: Option<&Value>) -> Option<(AskWhat, Kind)> {
    let why = params["reason"].as_str().filter(|why| !why.is_empty()).map(str::to_owned);
    Some(match method {
        "item/commandExecution/requestApproval" => command(params, why),
        "item/fileChange/requestApproval" => {
            let changes = item.map(|item| &item["changes"]).and_then(Value::as_array);
            let changes = changes.into_iter().flatten();
            let mut paths = Vec::new();
            let mut diffs = Vec::new();
            for change in changes {
                let Some(path) = change["path"].as_str() else { continue };
                let kind = change["kind"]["type"].as_str().unwrap_or_default();
                let (diff, ..) =
                    super::items::unified(kind, change["diff"].as_str().unwrap_or_default());
                paths.push(path.to_owned());
                diffs.push(format!("--- {path}\n+++ {path}\n{diff}"));
            }
            let detail = match params["grantRoot"].as_str() {
                Some(root) => format!("Write anywhere in {root}"),
                None if paths.is_empty() => "Files in this folder".to_owned(),
                None => paths.join("\n"),
            };
            let what = AskWhat::Permission {
                title: "Edit files".into(),
                detail,
                why,
                diff: (!diffs.is_empty()).then(|| diffs.join("\n")),
                always: vec![choice("session", "Yes, and don't ask again for these files", "")],
            };
            (what, Kind::Files)
        }
        "item/permissions/requestApproval" => {
            let permissions = params["permissions"].clone();
            let what = AskWhat::Permission {
                title: "Give Codex more access".into(),
                detail: access(&permissions),
                why,
                diff: None,
                always: vec![choice("session", "Yes, for the rest of this conversation", "")],
            };
            (what, Kind::Access { permissions })
        }
        "item/tool/requestUserInput" => {
            let questions = params["questions"].as_array()?.iter().filter_map(question).collect();
            (AskWhat::Question { questions }, Kind::Questions)
        }
        "mcpServer/elicitation/request" => elicitation(params),
        _ => return None,
    })
}

fn choice(id: &str, name: &str, detail: &str) -> Choice {
    Choice { id: id.into(), name: name.into(), detail: detail.into() }
}

fn command(params: &Value, why: Option<String>) -> (AskWhat, Kind) {
    let network = params["networkApprovalContext"]["host"].as_str();
    let offered = params["availableDecisions"].as_array();
    let offers = |decision: &str| offered.is_some_and(|all| all.iter().any(|d| d == decision));
    let mut always = Vec::new();
    let mut sends = Vec::new();
    if offers("acceptForSession") {
        let name = match network {
            Some(_) => "Yes, and allow this host for this conversation",
            None => "Yes, and don't ask again for this command in this conversation",
        };
        always.push(choice("session", name, ""));
        sends.push(("session".to_owned(), json!("acceptForSession")));
    }
    if let Some(prefix) = params["proposedExecpolicyAmendment"].as_array() {
        let words = prefix.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" ");
        let name = format!("Yes, and don't ask again for commands that start with `{words}`");
        always.push(choice("prefix", &name, ""));
        let amendment = json!({ "execpolicy_amendment": prefix });
        sends.push(("prefix".to_owned(), json!({ "acceptWithExecpolicyAmendment": amendment })));
    }
    let amendments = params["proposedNetworkPolicyAmendments"].as_array();
    for (number, amendment) in amendments.into_iter().flatten().enumerate() {
        let (Some(host), Some("allow")) =
            (amendment["host"].as_str(), amendment["action"].as_str())
        else {
            continue;
        };
        let id = format!("host-{number}");
        always.push(choice(&id, &format!("Yes, and always allow {host}"), ""));
        let apply = json!({ "network_policy_amendment": amendment });
        sends.push((id, json!({ "applyNetworkPolicyAmendment": apply })));
    }
    let (title, detail) = match network {
        Some(host) => ("Use the network", host.to_owned()),
        None => {
            let line = params["command"].as_str().unwrap_or_default();
            ("Run a command", super::items::unwrapped(line))
        }
    };
    let what = AskWhat::Permission { title: title.into(), detail, why, diff: None, always };
    (what, Kind::Command { always: sends })
}

/// The extra access in words.
fn access(permissions: &Value) -> String {
    let mut wanted = Vec::new();
    if permissions["network"]["enabled"] == true {
        wanted.push("Use the network".to_owned());
    }
    let files = &permissions["fileSystem"];
    for (key, verb) in [("read", "Read"), ("write", "Write to")] {
        for path in files[key].as_array().into_iter().flatten().filter_map(Value::as_str) {
            wanted.push(format!("{verb} {path}"));
        }
    }
    for entry in files["entries"].as_array().into_iter().flatten() {
        let verb = if entry["access"] == "read" { "Read" } else { "Write to" };
        let path = &entry["path"];
        let path = path["path"].as_str().or_else(|| path["pattern"].as_str());
        let line = format!("{verb} {}", path.unwrap_or("files of the system"));
        if !wanted.contains(&line) {
            wanted.push(line);
        }
    }
    if wanted.is_empty() { permissions.to_string() } else { wanted.join("\n") }
}

fn question(question: &Value) -> Option<Question> {
    let choices: Vec<Choice> = question["options"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|option| {
            let label = option["label"].as_str()?;
            Some(choice(label, label, option["description"].as_str().unwrap_or_default()))
        })
        .collect();
    let header = question["header"].as_str().unwrap_or_default();
    let text = question["question"].as_str().unwrap_or_default();
    Some(Question {
        id: question["id"].as_str()?.into(),
        text: if text.is_empty() { header.into() } else { text.into() },
        free: choices.is_empty() || question["isOther"] == true,
        secret: question["isSecret"] == true,
        many: false,
        choices,
    })
}

fn elicitation(params: &Value) -> (AskWhat, Kind) {
    let message = params["message"].as_str().unwrap_or_default();
    let fields = params["requestedSchema"]["properties"].as_object();
    let meta = &params["_meta"];
    // A form with nothing to fill in is a yes or no.
    if params["mode"] == "url" || fields.is_some_and(|fields| !fields.is_empty()) {
        let text = format!("Answer in the terminal: {message}");
        return (AskWhat::InTerminal { text }, Kind::Terminal);
    }
    let remember: Vec<String> = match &meta["persist"] {
        Value::String(one) => vec![one.clone()],
        Value::Array(all) => all.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect(),
        _ => Vec::new(),
    };
    let always = remember
        .iter()
        .map(|how| match how.as_str() {
            "session" => choice(how, "Yes, for the rest of this conversation", ""),
            _ => choice(how, "Yes, and don't ask again", ""),
        })
        .collect();
    let server = params["serverName"].as_str().unwrap_or_default();
    let what = AskWhat::Permission {
        title: format!("Use a tool of {server}"),
        detail: message.into(),
        why: None,
        diff: None,
        always,
    };
    (what, Kind::Tool { remember })
}

/// The reply that says what the person decided, and what they want Codex told as well.
pub fn reply(kind: &Kind, answer: &Answer) -> Option<(Value, Option<String>)> {
    let (allow, always, say) = match answer {
        Answer::Allow { always } => (true, always.as_deref(), None),
        Answer::Deny { say } => (false, None, say.clone().filter(|say| !say.trim().is_empty())),
        Answer::Replies { replies } => {
            return matches!(kind, Kind::Questions).then(|| (answers(replies), None));
        }
        Answer::Unknown => return None,
    };
    let result = match kind {
        // "decline" lets Codex carry on with its turn, whatever it listed.
        Kind::Command { .. } if !allow => json!({ "decision": "decline" }),
        Kind::Command { always: sends } => match always {
            Some(id) => json!({ "decision": sends.iter().find(|(known, _)| known == id)?.1 }),
            None => json!({ "decision": "accept" }),
        },
        Kind::Files => json!({ "decision": match (allow, always) {
            (false, _) => "decline",
            (true, None) => "accept",
            (true, Some(_)) => "acceptForSession",
        }}),
        Kind::Access { permissions } => match (allow, always) {
            (false, _) => json!({ "permissions": {} }),
            (true, None) => json!({ "permissions": permissions, "scope": "turn" }),
            (true, Some(_)) => json!({ "permissions": permissions, "scope": "session" }),
        },
        Kind::Tool { remember } => {
            let mut result = json!({ "action": if allow { "accept" } else { "decline" } });
            if let Some(how) = always.filter(|how| remember.iter().any(|known| known == how)) {
                result["_meta"] = json!({ "persist": how });
            }
            result
        }
        // Saying no to a question leaves it unanswered.
        Kind::Questions if !allow => json!({ "answers": {} }),
        Kind::Questions | Kind::Terminal => return None,
    };
    Some((result, say))
}

fn answers(replies: &[QuestionReply]) -> Value {
    let answers: Map<String, Value> = replies
        .iter()
        .map(|reply| {
            let mut words = reply.choices.clone();
            let typed = reply.text.as_deref().map(str::trim).filter(|typed| !typed.is_empty());
            // As the screen writes an answer of the person's own.
            words.extend(typed.map(|typed| format!("user_note: {typed}")));
            (reply.question.clone(), json!({ "answers": words }))
        })
        .collect();
    json!({ "answers": answers })
}

/// The message that answers questions which Codex asked in passing. Its screen writes it the same
/// way, so that Codex knows which question each answer is for.
pub fn passing_reply(item: &str, titles: &[String], replies: &[QuestionReply]) -> String {
    let answers: Vec<Value> = replies
        .iter()
        .filter_map(|reply| {
            let number: usize = reply.question.parse().ok()?;
            let answer = reply.choices.iter().chain(&reply.text).cloned().collect::<Vec<_>>();
            Some(json!({
                "answer": answer.join(", "),
                "question": titles.get(number)?,
                "questionItemId": json!(["request_user_input_async", item, number]).to_string(),
            }))
        })
        .collect();
    format!(
        "<send_user_message_question_reply>\n{}\n</send_user_message_question_reply>",
        Value::Array(answers)
    )
}

/// What a reply that was given at the desk says, in words.
pub fn words(result: &Value) -> String {
    if let Some(answers) = result["answers"].as_object() {
        let all = answers.values().flat_map(|answer| answer["answers"].as_array()).flatten();
        let all = all.filter_map(Value::as_str);
        let all = all.map(|word| word.strip_prefix("user_note: ").unwrap_or(word));
        return all.collect::<Vec<_>>().join(", ");
    }
    if let Some(permissions) = result["permissions"].as_object() {
        return if permissions.is_empty() { "Denied" } else { "Allowed" }.into();
    }
    let decision = match result["action"].as_str() {
        Some(action) => &Value::from(action),
        None => &result["decision"],
    };
    match decision.as_str() {
        Some("accept") => "Allowed",
        Some("decline") => "Denied",
        Some("cancel") => "Stopped",
        Some("acceptForSession") => "Always allowed",
        _ if decision.is_object() => "Always allowed",
        _ => "Answered",
    }
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offers_what_codex_offers() {
        let params = json!({
            "command": "/bin/zsh -lc 'git push'",
            "proposedExecpolicyAmendment": ["git", "push"],
            "availableDecisions": ["accept", "cancel"],
        });
        let (what, kind) = ask("item/commandExecution/requestApproval", &params, None).unwrap();
        let AskWhat::Permission { detail, always, .. } = what else { panic!() };
        assert_eq!(detail, "git push");
        assert_eq!(always.len(), 1);
        let allow = Answer::Allow { always: Some("prefix".into()) };
        let amendment = json!({ "execpolicy_amendment": ["git", "push"] });
        let expected = json!({ "decision": { "acceptWithExecpolicyAmendment": amendment } });
        assert_eq!(reply(&kind, &allow).unwrap().0, expected);
        let deny = Answer::Deny { say: Some("use a branch".into()) };
        assert_eq!(
            reply(&kind, &deny).unwrap(),
            (json!({ "decision": "decline" }), Some("use a branch".into()))
        );
    }

    #[test]
    fn writes_answers_as_the_screen_does() {
        let replies = vec![QuestionReply {
            question: "q".into(),
            choices: vec!["None of the above".into()],
            text: Some("Kiwi".into()),
        }];
        let result = answers(&replies);
        let expected = json!({ "q": { "answers": ["None of the above", "user_note: Kiwi"] } });
        assert_eq!(result["answers"], expected);
        assert_eq!(words(&result), "None of the above, Kiwi");
    }
}
