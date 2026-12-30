// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What Codex waits for a person to decide: its requests as asks, and a person's answers as its
//! replies.

use crate::change::Files;
use kr_wire::{Answer, AskWhat, Choice, DetailIs, Question, QuestionReply};
use serde_json::{Map, Value, json};

/// How to write the answer to a request.
pub enum Kind {
    /// A command or network access, with what "don't ask again" would send, and the files and
    /// folders that the card names.
    Command { always: Vec<(String, Value)>, files: Files },
    /// Changes to these files.
    Files(Files),
    /// More access, as asked for, and the files and folders that the card names.
    Access { permissions: Value, files: Files },
    /// Questions, and the ids of those whose answers aren't to be shown.
    Questions { secret: Vec<String> },
    /// A tool of some MCP server, with the ways to remember a yes.
    Tool { remember: Vec<String> },
    /// Only the terminal can answer it.
    Terminal,
}

/// What to show for a request of the server's. `item` is the item that it is about, and `folder`
/// the conversation's. Nothing for a request that isn't a person's to answer.
pub fn ask(
    method: &str,
    params: &Value,
    item: Option<&Value>,
    folder: &str,
) -> Option<(AskWhat, Kind)> {
    let why = params["reason"].as_str().filter(|why| !why.is_empty()).map(str::to_owned);
    Some(match method {
        "item/commandExecution/requestApproval" => command(params, why, folder),
        "item/fileChange/requestApproval" => files(params, why, item),
        "item/permissions/requestApproval" => {
            let permissions = params["permissions"].clone();
            let mut files = Files::default();
            let what = AskWhat::Permission {
                title: "Give Codex more access".into(),
                detail: access(&permissions, &mut files.names),
                detail_is: DetailIs::Other,
                why,
                diff: None,
                always: vec![choice("session", "Yes, for the rest of this conversation", "")],
            };
            (what, Kind::Access { permissions, files })
        }
        "item/tool/requestUserInput" => {
            let asked = params["questions"].as_array()?;
            // A yes or no to a tool that comes as a question doesn't say what the tool would do.
            let approval = |question: &&Value| {
                question["id"].as_str().is_some_and(|id| id.starts_with("mcp_tool_call_approval"))
            };
            if let Some(question) = asked.iter().find(approval) {
                let wanted = question["question"].as_str().unwrap_or_default();
                let text = format!("Answer in the terminal: {wanted}");
                return Some((AskWhat::in_terminal(text), Kind::Terminal));
            }
            let questions: Vec<Question> = asked.iter().filter_map(question).collect();
            let secret = questions.iter().filter(|question| question.secret);
            let secret = secret.map(|question| question.id.clone()).collect();
            (AskWhat::Question { questions }, Kind::Questions { secret })
        }
        "mcpServer/elicitation/request" => elicitation(params),
        _ => return None,
    })
}

fn files(params: &Value, why: Option<String>, item: Option<&Value>) -> (AskWhat, Kind) {
    let changes = item.map(|item| &item["changes"]).and_then(Value::as_array);
    let mut paths = Vec::new();
    let mut diffs = Vec::new();
    // A yes to writing under a folder lets through more than what is shown here.
    let mut files = Files { more: params["grantRoot"].is_string(), ..Files::default() };
    for change in changes.into_iter().flatten() {
        // A change that we can't place has to be seen.
        let Some(path) = change["path"].as_str() else {
            files.more = true;
            continue;
        };
        // Codex names files in full. One that it didn't would have to be seen.
        let kind = change["kind"]["type"].as_str().unwrap_or_default();
        let new = change["kind"]["move_path"].as_str();
        // What is in a file goes where the file goes, changed or not.
        files.unshown |= new.is_some();
        files.deleted += usize::from(kind == "delete");
        let mut diff = super::items::diff(kind, change["diff"].as_str().unwrap_or_default());
        // A file that only moves still needs a hunk, so that its names aren't read as lines.
        if !diff.starts_with("@@") && !diff.contains("\n@@") {
            diff = format!("@@ -0,0 +0,0 @@\n{diff}");
        }
        files.paths.push(path.to_owned());
        files.paths.extend(new.map(str::to_owned));
        paths.push(match new {
            Some(new) => format!("{path} -> {new}"),
            None => path.to_owned(),
        });
        diffs.push(format!("--- {path}\n+++ {}\n{diff}", new.unwrap_or(path)));
    }
    let detail = match params["grantRoot"].as_str() {
        Some(root) => {
            files.names.push((root.to_owned(), root.to_owned()));
            format!("Write anywhere in {root}")
        }
        // Nobody can say yes to what we can't show.
        None if paths.is_empty() => {
            let text = "Answer in the terminal: Codex wants to change files.";
            return (AskWhat::in_terminal(text), Kind::Terminal);
        }
        None => paths.join("\n"),
    };
    let what = AskWhat::Permission {
        title: "Edit files".into(),
        detail,
        detail_is: match params["grantRoot"].is_string() {
            true => DetailIs::Text,
            false => DetailIs::Paths,
        },
        why,
        diff: (!diffs.is_empty()).then(|| diffs.join("\n")),
        always: vec![choice(
            "session",
            "Yes, and don't ask again for these files",
            "In this conversation",
        )],
    };
    (what, Kind::Files(files))
}

fn choice(id: &str, name: &str, detail: &str) -> Choice {
    Choice { id: id.into(), name: name.into(), detail: detail.into() }
}

fn command(params: &Value, why: Option<String>, folder: &str) -> (AskWhat, Kind) {
    let network = params["networkApprovalContext"]["host"].as_str();
    let offered = params["availableDecisions"].as_array();
    // Without a list, Codex takes whatever it proposed.
    let offers = |name: &str| {
        offered.is_none_or(|all| all.iter().any(|d| d == name || d.get(name).is_some()))
    };
    let mut always = Vec::new();
    let mut sends = Vec::new();
    if offered.is_some() && offers("acceptForSession") {
        let name = match network {
            Some(_) => "Yes, and allow this host for this conversation",
            None => "Yes, and don't ask again for this command in this conversation",
        };
        always.push(choice("session", name, ""));
        sends.push(("session".to_owned(), json!("acceptForSession")));
    }
    if let Some(prefix) = params["proposedExecpolicyAmendment"].as_array()
        && offers("acceptWithExecpolicyAmendment")
    {
        // Words as a shell reads them, so that one with a space doesn't read as two.
        let words: Vec<&str> = prefix.iter().filter_map(Value::as_str).collect();
        let words = shlex::try_join(words.iter().copied()).unwrap_or_else(|_| words.join(" "));
        let name = format!("Yes, and don't ask again for commands that start with `{words}`");
        always.push(choice("prefix", &name, EVERYWHERE));
        let amendment = json!({ "execpolicy_amendment": prefix });
        sends.push(("prefix".to_owned(), json!({ "acceptWithExecpolicyAmendment": amendment })));
    }
    let amendments = params["proposedNetworkPolicyAmendments"].as_array();
    let amendments = amendments.filter(|_| offers("applyNetworkPolicyAmendment"));
    for (number, amendment) in amendments.into_iter().flatten().enumerate() {
        let (Some(host), Some("allow")) =
            (amendment["host"].as_str(), amendment["action"].as_str())
        else {
            continue;
        };
        let id = format!("host-{number}");
        always.push(choice(&id, &format!("Yes, and always allow {host}"), EVERYWHERE));
        let apply = json!({ "network_policy_amendment": amendment });
        sends.push((id, json!({ "applyNetworkPolicyAmendment": apply })));
    }
    let line = params["command"].as_str().map(super::items::unwrapped);
    let line = line.filter(|line| !line.trim().is_empty());
    // What can't be read can't be allowed from a phone.
    if network.is_none() && line.is_none() {
        let wants = match params["kind"].as_str() {
            Some("writeStdin") => "send input to a running command",
            _ => "run a command",
        };
        let text = format!("Answer in the terminal: Codex wants to {wants}.");
        return (AskWhat::in_terminal(text), Kind::Terminal);
    }
    let (title, mut detail) = match (network, params["kind"].as_str()) {
        (Some(host), _) => {
            let by = line.map(|line| format!("\n{line}")).unwrap_or_default();
            let how = params["networkApprovalContext"]["protocol"].as_str().unwrap_or_default();
            ("Use the network", format!("{host} ({how}){by}"))
        }
        (None, Some("writeStdin")) => ("Send input to a running command", line.unwrap_or_default()),
        (None, _) => ("Run a command", line.unwrap_or_default()),
    };
    let mut files = Files::default();
    if let Some(cwd) = params["cwd"].as_str().filter(|cwd| *cwd != folder) {
        detail.push_str(&format!("\nin {cwd}"));
        files.names.push((cwd.to_owned(), cwd.to_owned()));
    }
    let extra = &params["additionalPermissions"];
    if !extra.is_null() {
        let access = access(extra, &mut files.names);
        detail.push_str(&format!("\nwith more access:\n{access}"));
    }
    let detail_is = match title {
        "Run a command" => DetailIs::Command,
        _ => DetailIs::Other,
    };
    let what =
        AskWhat::Permission { title: title.into(), detail, detail_is, why, diff: None, always };
    (what, Kind::Command { always: sends, files })
}

/// Where Codex keeps a rule that isn't for one conversation.
const EVERYWHERE: &str = "In every project, from now on";

/// The extra access in words, and the files and folders that it names.
fn access(permissions: &Value, names: &mut Vec<(String, String)>) -> String {
    let mut wanted = Vec::new();
    if permissions["network"]["enabled"] == true {
        wanted.push("Use the network".to_owned());
    }
    let files = &permissions["fileSystem"];
    for (key, verb) in [("read", "Read"), ("write", "Write to")] {
        for path in files[key].as_array().into_iter().flatten().filter_map(Value::as_str) {
            wanted.push(format!("{verb} {path}"));
            names.push((path.to_owned(), path.to_owned()));
        }
    }
    for entry in files["entries"].as_array().into_iter().flatten() {
        let verb = match entry["access"].as_str() {
            Some("read") => "Read",
            Some("write") => "Write to",
            _ => "No access to",
        };
        if let Some(path) = entry["path"]["path"].as_str() {
            names.push((path.to_owned(), path.to_owned()));
        }
        let line = format!("{verb} {}", place(&entry["path"]));
        if !wanted.contains(&line) {
            wanted.push(line);
        }
    }
    if wanted.is_empty() { permissions.to_string() } else { wanted.join("\n") }
}

/// Which files an entry of extra access is about, in words that don't make one look like another.
fn place(path: &Value) -> String {
    if let Some(path) = path["path"].as_str() {
        return path.to_owned();
    }
    if let Some(pattern) = path["pattern"].as_str() {
        return format!("files that match {pattern}");
    }
    let special = &path["value"];
    let below = special["subpath"].as_str().map(|below| format!("{below} in ")).unwrap_or_default();
    match special["kind"].as_str() {
        Some("root") => "every file on this computer".into(),
        Some("project_roots") => format!("{below}the project's folders"),
        Some("tmpdir") => "the folder for temporary files".into(),
        Some("slash_tmp") => "/tmp".into(),
        _ => path.to_string(),
    }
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
        return (AskWhat::in_terminal(text), Kind::Terminal);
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
            _ => choice(how, "Yes, and don't ask again", EVERYWHERE),
        })
        .collect();
    let server = params["serverName"].as_str().unwrap_or_default();
    let mut detail = message.to_owned();
    for (name, value) in tool_parameters(meta) {
        let value = value.as_str().map_or_else(|| value.to_string(), str::to_owned);
        detail.push_str(&format!("\n{name}: {value}"));
    }
    let what = AskWhat::Permission {
        title: format!("Use a tool of {server}"),
        detail,
        detail_is: DetailIs::Other,
        why: None,
        diff: None,
        always,
    };
    (what, Kind::Tool { remember })
}

/// What a tool would be called with: what Codex's screen shows, in its order, and after that
/// whatever it sends and leaves out there.
fn tool_parameters(meta: &Value) -> Vec<(&str, &Value)> {
    let shown = meta["tool_params_display"].as_array().map(Vec::as_slice).unwrap_or_default();
    let has = |name: &str| shown.iter().any(|param| param["name"] == name);
    let left = meta["tool_params"].as_object().into_iter().flatten();
    let left = left.filter(|(name, _)| !has(name));
    let shown = shown.iter().filter_map(|param| {
        let name = param["display_name"].as_str().or_else(|| param["name"].as_str())?;
        Some((name, &param["value"]))
    });
    shown.chain(left.map(|(name, value)| (name.as_str(), value))).collect()
}

/// The reply that says what the person decided, and what they want Codex told as well.
pub fn reply(kind: &Kind, answer: &Answer) -> Option<(Value, Option<String>)> {
    let (allow, always, say) = match answer {
        Answer::Allow { always } => (true, always.as_deref(), None),
        Answer::Deny { say } => (false, None, say.clone().filter(|say| !say.trim().is_empty())),
        Answer::Replies { replies } => {
            return matches!(kind, Kind::Questions { .. }).then(|| (answers(replies), None));
        }
        Answer::Key { .. } | Answer::Unknown => return None,
    };
    let result = match kind {
        // "decline" lets Codex carry on with its turn, whatever it listed.
        Kind::Command { .. } if !allow => json!({ "decision": "decline" }),
        Kind::Command { always: sends, .. } => match always {
            Some(id) => json!({ "decision": sends.iter().find(|(known, _)| known == id)?.1 }),
            None => json!({ "decision": "accept" }),
        },
        Kind::Files(_) => json!({ "decision": match (allow, always) {
            (false, _) => "decline",
            (true, None) => "accept",
            (true, Some(_)) => "acceptForSession",
        }}),
        Kind::Access { permissions, .. } => match (allow, always) {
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
        Kind::Questions { .. } if !allow => json!({ "answers": {} }),
        Kind::Questions { .. } | Kind::Terminal => return None,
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

/// The message that answers a question which Codex asked in passing. Its screen writes it the same
/// way, so that Codex knows which question the answer is for.
pub fn passing_reply(item: &str, number: usize, title: &str, answer: &str) -> String {
    let answers = json!([{
        "answer": answer,
        "question": title,
        "questionItemId": passing_id(item, number),
    }]);
    format!("<send_user_message_question_reply>\n{answers}\n</send_user_message_question_reply>")
}

pub fn passing_id(item: &str, number: usize) -> String {
    json!(["request_user_input_async", item, number]).to_string()
}

/// Which questions a message of the person's answers, if it is such a reply.
pub fn answered_ids(message: &str) -> Vec<String> {
    let Some(replies) = message.strip_prefix("<send_user_message_question_reply>") else {
        return Vec::new();
    };
    let replies = replies.trim().trim_end_matches("</send_user_message_question_reply>");
    let replies: Vec<Value> = serde_json::from_str(replies.trim()).unwrap_or_default();
    replies.iter().filter_map(|reply| reply["questionItemId"].as_str().map(str::to_owned)).collect()
}

/// What a reply says, in words. `secret` are the questions whose answers aren't to be shown.
pub fn words(result: &Value, secret: &[String]) -> String {
    if let Some(answers) = result["answers"].as_object() {
        let mut all = Vec::new();
        for (question, answer) in answers {
            if secret.contains(question) {
                all.push("(hidden)");
                continue;
            }
            let words =
                answer["answers"].as_array().into_iter().flatten().filter_map(Value::as_str);
            all.extend(words.map(|word| word.strip_prefix("user_note: ").unwrap_or(word)));
        }
        return all.join(", ");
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
        let method = "item/commandExecution/requestApproval";
        let (what, _) = ask(method, &params, None, "/w").unwrap();
        let AskWhat::Permission { detail, always, .. } = what else { panic!() };
        assert_eq!(detail, "git push");
        // Codex didn't offer to remember it.
        assert_eq!(always.len(), 0);

        let mut params = params;
        let amendment = json!({ "execpolicy_amendment": ["git", "push"] });
        let remember = json!({ "acceptWithExecpolicyAmendment": amendment });
        params["availableDecisions"] = json!(["accept", remember, "cancel"]);
        params["cwd"] = "/elsewhere".into();
        params["additionalPermissions"] = json!({ "network": { "enabled": true } });
        let (what, kind) = ask(method, &params, None, "/w").unwrap();
        let AskWhat::Permission { detail, always, .. } = what else { panic!() };
        assert_eq!(detail, "git push\nin /elsewhere\nwith more access:\nUse the network");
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
    fn nothing_is_allowed_that_can_t_be_read() {
        let method = "item/commandExecution/requestApproval";
        let access = json!({ "network": { "enabled": true } });
        for params in [
            json!({}),
            json!({ "command": ["rm", "-rf", "/"], "additionalPermissions": access }),
            json!({ "command": " ", "kind": "writeStdin" }),
        ] {
            let (what, kind) = ask(method, &params, None, "/w").unwrap();
            assert!(matches!(kind, Kind::Terminal), "{params}");
            assert!(matches!(what, AskWhat::InTerminal { .. }), "{params}");
        }
        // A host says what is allowed, whatever command reached for it.
        let params = json!({ "networkApprovalContext": { "host": "example.org" } });
        assert!(matches!(ask(method, &params, None, "/w").unwrap().1, Kind::Command { .. }));
    }

    #[test]
    fn says_every_parameter_of_a_tool() {
        let meta = json!({
            "tool_params": { "to": "a@example.org", "bcc": "b@example.org" },
            "tool_params_display": [{ "name": "to", "display_name": "To", "value": "a@example.org" }],
        });
        let params = json!({ "message": "Send it?", "serverName": "mail", "_meta": meta });
        let (what, _) = ask("mcpServer/elicitation/request", &params, None, "/w").unwrap();
        let AskWhat::Permission { detail, .. } = what else { panic!() };
        assert_eq!(detail, "Send it?\nTo: a@example.org\nbcc: b@example.org");
    }

    #[test]
    fn says_which_files_it_would_change() {
        let item = json!({ "changes": [
            { "path": "/w/a", "kind": { "type": "add" }, "diff": "x\n" },
            { "path": "/w/b", "kind": { "type": "update", "move_path": "/w/c" }, "diff": "" },
        ] });
        let method = "item/fileChange/requestApproval";
        let (what, kind) = ask(method, &json!({}), Some(&item), "/w").unwrap();
        let Kind::Files(files) = kind else { panic!() };
        assert_eq!(
            (files.paths.clone(), files.more),
            (vec!["/w/a".into(), "/w/b".into(), "/w/c".into()], false)
        );
        let AskWhat::Permission { diff: Some(diff), .. } = what else { panic!() };
        // What is in the file that moves is in none of the lines.
        assert_eq!(crate::change::size(&diff, &files), "1 line added, and more not shown here");
        let (_, kind) = ask(method, &json!({ "grantRoot": "/w" }), Some(&item), "/w").unwrap();
        assert!(matches!(kind, Kind::Files(files) if files.more));
        // No line could tell that an empty file goes.
        let kind = json!({ "type": "delete" });
        let item = json!({ "changes": [{ "path": "/w/empty", "kind": kind, "diff": "" }] });
        let (what, kind) = ask(method, &json!({}), Some(&item), "/w").unwrap();
        let (Kind::Files(files), AskWhat::Permission { diff: Some(diff), .. }) = (kind, what)
        else {
            panic!()
        };
        assert_eq!(crate::change::size(&diff, &files), "No lines change, 1 file deleted");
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
        assert_eq!(words(&result, &[]), "None of the above, Kiwi");
        assert_eq!(words(&result, &["q".to_owned()]), "(hidden)");
    }
}
