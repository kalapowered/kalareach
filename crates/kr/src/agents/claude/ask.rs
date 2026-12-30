// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! What Claude Code waits for, and what its hook prints when a person has decided.

use super::text::short;
use super::{screen, tools};
use crate::change::{self, Files};
use kr_wire::{Answer, AskWhat, Choice, Question};
use serde_json::{Value, json};
use std::borrow::Borrow;

/// The most of a command or a plan that stays in the conversation. The ask itself has more.
const LINE: usize = 16 * 1024;
/// A plan can be approved with edits going through from then on.
const EDITS: &str = "edits";
/// What Claude Code's "accept edits" lets it do without asking.
const EDITING: &str =
    "Then it changes files without asking, also with rm, mv and cp in this folder.";

/// What a plain Allow on a plan leads to, from the mode that was on before it. Auto can't be set
/// by a hook: Claude Code then takes a yes for "accept edits".
pub fn after_plan(back: &str) -> &'static str {
    match back {
        "acceptEdits" | "auto" => "Allow: then it changes files without asking.",
        "bypassPermissions" => "Allow: then it does everything without asking.",
        _ => "Allow: then it asks before each change.",
    }
}

pub fn what(tool: &str, input: &Value, suggestions: &Value) -> AskWhat {
    if tool == "AskUserQuestion" {
        return AskWhat::Question { questions: questions(input) };
    }
    let field = |key: &str| input[key].as_str().unwrap_or_default().to_owned();
    let mut why = None;
    let mut diff = None;
    let (title, detail) = match tool {
        "Bash" | "PowerShell" => {
            why = input["description"].as_str().map(str::to_owned);
            // In the title, which every view shows and none cuts: a yes gives this command the
            // whole computer.
            let title = match input["dangerouslyDisableSandbox"] == true {
                true => "Run a command outside the sandbox",
                false => "Run a command",
            };
            (title.to_owned(), field("command"))
        }
        "Edit" => {
            diff = Some(tools::change(&field("old_string"), &field("new_string")));
            ("Change a file".to_owned(), field("file_path"))
        }
        "Write" => {
            diff = Some(tools::change("", &field("content")));
            ("Write a file".to_owned(), field("file_path"))
        }
        "NotebookEdit" => {
            diff = input["new_source"]
                .as_str()
                .filter(|_| input["edit_mode"] != "delete")
                .map(|source| tools::change("", source));
            ("Change a notebook".to_owned(), field("notebook_path"))
        }
        "Read" => ("Read a file".to_owned(), field("file_path")),
        "Glob" | "Grep" => {
            let detail = format!("{} {}", field("pattern"), field("path"));
            ("Look through files".to_owned(), detail.trim_end().to_owned())
        }
        "WebFetch" => ("Open a web page".to_owned(), field("url")),
        "WebSearch" => ("Search the web".to_owned(), field("query")),
        "ExitPlanMode" => ("Start on this plan".to_owned(), field("plan")),
        _ => match tool.strip_prefix("mcp__").and_then(|rest| rest.split_once("__")) {
            Some((server, name)) => (format!("Use {server}"), format!("{name} {input}")),
            None => (format!("Use {tool}"), input.to_string()),
        },
    };
    let always = match tool {
        "ExitPlanMode" => vec![Choice {
            id: EDITS.to_owned(),
            name: "Yes, and accept edits".to_owned(),
            detail: EDITING.to_owned(),
        }],
        _ => always(suggestions),
    };
    AskWhat::Permission { title, detail, why, diff, always }
}

/// Whether the desk may show a reason beside this request that only its screen tells.
pub fn has_reason(event: &Value) -> bool {
    !matches!(event["tool_name"].as_str(), Some("AskUserQuestion" | "ExitPlanMode"))
}

/// What the desk's dialog for this call says about why Claude Code asks. Empty where that is
/// nothing, and `None` where the dialog isn't there to be read.
pub fn reason(rows: &[String], tool: &str, input: &Value) -> Option<String> {
    let field = |key: &str| input[key].as_str().unwrap_or_default();
    let name = |path: &str| path.rsplit(['/', '\\']).next().unwrap_or_default().to_owned();
    // What tells this call's dialog from the one for another call.
    let (words, file) = match tool {
        "Bash" | "PowerShell" => (field("command").to_owned(), false),
        "WebFetch" => (field("url").to_owned(), false),
        "Read" => (name(field("file_path")), false),
        "Edit" | "Write" => (name(field("file_path")), true),
        "NotebookEdit" => (name(field("notebook_path")), true),
        // "Use probe" for `mcp__probe__deploy_it` is headed "probe — Deploy It Tool".
        _ => (tool.rsplit("__").next().unwrap_or_default().replace(['_', '-'], ""), false),
    };
    let words = words.chars().filter(|c| !c.is_whitespace()).flat_map(char::to_lowercase);
    let words: Vec<char> = words.collect();
    // By its end: a dialog that is too tall has lost its top.
    let words: String = words[words.len().saturating_sub(60)..].iter().collect();
    screen::asks_about(rows, &words).then(|| screen::reason(rows, file)).flatten()
}

/// Why this is asked, for the card. `read` is what the desk's dialog said, if it could be read.
pub fn why(event: &Value, read: Option<&str>) -> Option<String> {
    if let Some(read) = read.filter(|read| !read.is_empty()) {
        return Some(read.to_owned());
    }
    // With an ordinary question come the ways to say "and don't ask again". Without that list, a
    // hook or a rule of the person's wants this asked. An empty one is Claude Code's own caution.
    let missing = has_reason(event)
        && match event["permission_suggestions"].as_array() {
            None => true,
            Some(ways) => ways.is_empty() && read.is_none(),
        };
    // Nor does the desk while a subagent in the background waits for a phone.
    let says = match event["agent_id"].is_string() {
        true => "A hook, a rule or a check of Claude Code wants this asked. It doesn't say why.",
        false => "The computer shows why it asks.",
    };
    missing.then(|| says.to_owned())
}

/// The files that a tool would change, for one that works in the folder `from`.
pub fn files(tool: &str, input: &Value, from: &str) -> Files {
    let key = match tool {
        "Edit" | "Write" => "file_path",
        "NotebookEdit" => "notebook_path",
        // What the card names to be read is looked at too: a link can lead it anywhere.
        "Read" | "Glob" | "Grep" => {
            let path = input[if tool == "Read" { "file_path" } else { "path" }].as_str();
            let names = path.map(|path| (path.to_owned(), change::resolved(path, from)));
            return Files { names: names.into_iter().collect(), ..Files::default() };
        }
        _ => return Files::default(),
    };
    let path = input[key].as_str().map(|path| change::resolved(path, from));
    // A cell that is replaced or deleted goes, and nothing here says what was in it.
    let cell = tool == "NotebookEdit" && input["edit_mode"] != "insert";
    Files {
        // One that doesn't name its file can't be placed.
        more: path.is_none(),
        paths: path.into_iter().collect(),
        every_place: input["replace_all"] == true,
        whole: match tool {
            "Write" => Some("file"),
            _ if cell => Some("cell"),
            _ => None,
        },
        unshown: cell,
        ..Files::default()
    }
}

/// What the person is shown of a change: the file by its full name, and for an edit the whole
/// lines that it changes.
pub fn shown(tool: &str, input: &Value, files: &mut Files) -> Value {
    let mut shown = input.clone();
    let [path] = files.paths.as_slice() else { return shown };
    for key in ["file_path", "notebook_path"] {
        if shown[key].is_string() {
            shown[key] = path.as_str().into();
        }
    }
    let (old, new) = (input["old_string"].as_str(), input["new_string"].as_str());
    if let ("Edit", Some(old), Some(new)) = (tool, old, new) {
        match change::whole_lines(path, old, new, files.every_place) {
            Some((old, new, same)) => {
                shown["old_string"] = old.into();
                shown["new_string"] = new.into();
                files.unshown = !same;
            }
            // A new file has nothing around it.
            None => files.unshown = !old.is_empty(),
        }
    }
    shown
}

/// The ask as a line of the conversation.
pub fn headline(what: &AskWhat) -> (String, String) {
    match what {
        AskWhat::Permission { title, detail, .. } => (title.clone(), short(detail, LINE)),
        AskWhat::Question { questions } => {
            let first = questions.first().map(|question| question.text.as_str());
            (short(first.unwrap_or_default(), 120), String::new())
        }
        AskWhat::InTerminal { text, .. } => (text.clone(), String::new()),
        AskWhat::Unknown => (String::new(), String::new()),
    }
}

fn questions(input: &Value) -> Vec<Question> {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let questions = input["questions"].as_array().into_iter().flatten().enumerate();
    questions
        .map(|(number, question)| {
            let options = question["options"].as_array().into_iter().flatten();
            let choices = options
                .map(|option| Choice {
                    id: text(&option["label"]),
                    name: text(&option["label"]),
                    detail: text(&option["description"]),
                })
                .collect();
            Question {
                id: number.to_string(),
                text: text(&question["question"]),
                choices,
                many: question["multiSelect"] == true,
                free: true,
                secret: false,
            }
        })
        .collect()
}

/// The ways of "and don't ask again" that Claude Code offers. A choice's id is its place in the
/// list.
/// The words of a choice, if they fit on its button. A yes takes all of a list, so a choice that
/// shows a part of it isn't offered.
fn whole(each: &[impl Borrow<str>]) -> Option<String> {
    let words = each.join(", ");
    (!words.is_empty() && words.chars().count() <= 80).then_some(words)
}

/// The folders that a yes would let Claude Code work in, where a button offers that.
pub fn offered_folders(suggestions: &Value) -> Vec<String> {
    let each = suggestions.as_array().into_iter().flatten();
    let offered = each.filter(|one| !always(&json!([one])).is_empty());
    let folders = offered.filter(|one| one["type"] == "addDirectories");
    let folders = folders.flat_map(|one| one["directories"].as_array().into_iter().flatten());
    folders.filter_map(Value::as_str).map(str::to_owned).collect()
}

fn always(suggestions: &Value) -> Vec<Choice> {
    let suggestions = suggestions.as_array().into_iter().flatten().enumerate();
    suggestions
        .filter_map(|(number, suggestion)| {
            let each = |key: &str| {
                let list = suggestion[key].as_array().into_iter().flatten();
                list.cloned().collect::<Vec<_>>()
            };
            let name = match suggestion["type"].as_str()? {
                "addRules" if suggestion["behavior"] == "allow" => {
                    let rules: Vec<_> = each("rules").iter().map(covers).collect();
                    format!("Always allow {}", whole(&rules)?)
                }
                "setMode" if suggestion["mode"] == "acceptEdits" => "Allow all edits".to_owned(),
                "addDirectories" => {
                    let folders = each("directories");
                    let folders: Vec<_> = folders.iter().filter_map(Value::as_str).collect();
                    format!("Allow the folder {}", whole(&folders)?)
                }
                _ => return None,
            };
            let how_long = match suggestion["destination"].as_str() {
                Some("session") => "Until Claude Code quits",
                Some("localSettings") => "In this project, for you",
                Some("projectSettings") => "In this project, for everybody",
                Some("userSettings") => "Everywhere",
                _ => "",
            };
            let detail = match suggestion["type"] == "setMode" {
                true => format!("{EDITING} {how_long}").trim_end().to_owned(),
                false => how_long.to_owned(),
            };
            Some(Choice { id: number.to_string(), name, detail })
        })
        .collect()
}

/// All that a rule of Claude Code's lets through, in words.
fn covers(rule: &Value) -> String {
    let tool = rule["toolName"].as_str().unwrap_or_default();
    let shell = matches!(tool, "Bash" | "PowerShell");
    match rule["ruleContent"].as_str() {
        None if shell => "every command".to_owned(),
        None => tool.to_owned(),
        Some(start) if shell => match start.strip_suffix(":*").or(start.strip_suffix(" *")) {
            Some(start) => format!("commands that start with `{start}`"),
            None => start.to_owned(),
        },
        Some(content) => format!("{tool} {content}"),
    }
}

fn set_mode(mode: &str) -> Value {
    json!({ "type": "setMode", "mode": mode, "destination": "session" })
}

/// What the `PermissionRequest` hook prints for this answer. `back`: the mode before a plan.
pub fn output(
    answer: &Answer,
    tool: &str,
    input: &Value,
    suggestions: &Value,
    back: &str,
) -> Option<Value> {
    let decision = match answer {
        Answer::Allow { always } => {
            let mut decision = json!({ "behavior": "allow" });
            // For these two, Claude Code takes a yes only with the input beside it.
            if matches!(tool, "ExitPlanMode" | "AskUserQuestion") {
                decision["updatedInput"] = input.clone();
            }
            let also = match always.as_deref() {
                // After a plan, Claude Code takes a plain yes for "and accept edits": say which
                // mode follows. A hook can't set auto, and accept edits is the nearest to it.
                None if tool == "ExitPlanMode" && back != "auto" => {
                    Some(set_mode(if back.is_empty() { "default" } else { back }))
                }
                Some(EDITS) if tool == "ExitPlanMode" => Some(set_mode("acceptEdits")),
                Some(id) => id.parse::<usize>().ok().and_then(|at| suggestions.get(at)).cloned(),
                None => None,
            };
            if let Some(also) = also {
                decision["updatedPermissions"] = json!([also]);
            }
            decision
        }
        Answer::Deny { say } => match say.as_deref().map(str::trim).filter(|say| !say.is_empty()) {
            Some(say) => json!({
                "behavior": "deny",
                "message": format!("The person said no, and wrote: {say}"),
            }),
            // Like "No" at the desk: it stops and waits to be told something.
            None => {
                json!({ "behavior": "deny", "message": "The person said no.", "interrupt": true })
            }
        },
        Answer::Replies { replies } => {
            let questions = questions(input);
            let answers: serde_json::Map<String, Value> = replies
                .iter()
                .filter_map(|reply| {
                    let question = questions.iter().find(|one| one.id == reply.question)?;
                    let said = reply.choices.iter().chain(&reply.text);
                    let said: Vec<_> = said.filter(|one| !one.is_empty()).cloned().collect();
                    Some((question.text.clone(), Value::String(said.join(", "))))
                })
                .collect();
            let mut updated = input.clone();
            updated["answers"] = Value::Object(answers);
            json!({ "behavior": "allow", "updatedInput": updated })
        }
        Answer::Key { .. } | Answer::Unknown => return None,
    };
    Some(json!(
        { "hookSpecificOutput": { "hookEventName": "PermissionRequest", "decision": decision } }
    ))
}

/// The answer as a few words for the conversation.
pub fn in_words(answer: &Answer) -> String {
    match answer {
        Answer::Allow { always: None } => "Allowed".to_owned(),
        Answer::Allow { always: Some(_) } => "Always allowed".to_owned(),
        Answer::Deny { say: Some(say) } if !say.trim().is_empty() => format!("Denied: {say}"),
        Answer::Deny { .. } => "Denied".to_owned(),
        Answer::Replies { replies } => {
            let said = replies.iter().flat_map(|reply| reply.choices.iter().chain(&reply.text));
            said.cloned().collect::<Vec<_>>().join(", ")
        }
        Answer::Key { .. } | Answer::Unknown => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_yes_to_a_plan_goes_back_to_the_mode_before_it() {
        let mode = |always: Option<&str>, back| {
            let answer = Answer::Allow { always: always.map(str::to_owned) };
            let out = output(&answer, "ExitPlanMode", &json!({}), &Value::Null, back).unwrap();
            out["hookSpecificOutput"]["decision"]["updatedPermissions"][0]["mode"].clone()
        };
        assert_eq!(mode(None, "auto"), Value::Null);
        assert!(after_plan("auto").contains("without asking"));
        assert!(after_plan("").contains("asks before"));
        assert_eq!(mode(None, ""), "default");
        assert_eq!(mode(None, "default"), "default");
        assert_eq!(mode(Some("edits"), "default"), "acceptEdits");
    }

    #[test]
    fn says_when_a_command_would_run_outside_the_sandbox() {
        let title = |input: Value| headline(&what("Bash", &input, &Value::Null)).0;
        assert_eq!(title(json!({ "command": "make" })), "Run a command");
        let input = json!({ "command": "make", "dangerouslyDisableSandbox": true });
        assert_eq!(title(input), "Run a command outside the sandbox");
        let input = json!({ "command": "make", "dangerouslyDisableSandbox": false });
        assert_eq!(title(input), "Run a command");
    }

    #[test]
    fn says_that_there_is_a_reason_where_it_cannot_be_read() {
        let ask = |ways: Value| {
            let mut event = json!({ "tool_name": "Bash", "tool_input": { "command": "make" } });
            if !ways.is_null() {
                event["permission_suggestions"] = ways;
            }
            event
        };
        let there = Some("The computer shows why it asks.".to_owned());
        assert_eq!(why(&ask(Value::Null), None), there);
        assert_eq!(why(&ask(Value::Null), Some("")), there);
        assert_eq!(why(&ask(Value::Null), Some("It is live.")).as_deref(), Some("It is live."));
        assert_eq!(why(&ask(json!([])), None), there);
        assert_eq!(why(&ask(json!([])), Some("")), None);
        assert_eq!(why(&ask(json!([{ "type": "addRules" }])), None), None);
        assert_eq!(why(&json!({ "tool_name": "AskUserQuestion" }), None), None);
        let mut subagent = ask(Value::Null);
        subagent["agent_id"] = "a1".into();
        assert!(why(&subagent, None).unwrap().ends_with("It doesn't say why."));
    }

    #[test]
    fn says_which_files_a_tool_would_change() {
        let input = json!({ "file_path": "/w/a", "old_string": "x", "new_string": "y", "replace_all": true });
        let changed = files("Edit", &input, "/w");
        assert_eq!((changed.paths, changed.every_place), (vec!["/w/a".to_owned()], true));
        let input = json!({ "notebook_path": "/w/n.ipynb", "new_source": "print(1)" });
        assert_eq!(files("NotebookEdit", &input, "/w").paths, ["/w/n.ipynb"]);
        let AskWhat::Permission { diff, .. } = what("NotebookEdit", &input, &Value::Null) else {
            panic!("not a permission")
        };
        assert_eq!(diff.as_deref(), Some("+print(1)\n"));
        assert!(files("Bash", &json!({ "command": "ls" }), "/w").paths.is_empty());
        let w = std::env::temp_dir().display().to_string();
        let read = files("Read", &json!({ "file_path": "docs/a" }), &w);
        assert_eq!(read.names, [("docs/a".to_owned(), change::resolved("docs/a", &w))]);
    }

    #[test]
    fn a_card_says_what_its_yes_covers() {
        let input = json!({ "command": "curl x", "dangerouslyDisableSandbox": true });
        let rules = json!([{ "type": "addRules", "behavior": "allow", "destination": "localSettings",
            "rules": [{ "toolName": "Bash", "ruleContent": "curl:*" },
                      { "toolName": "Read", "ruleContent": "//etc/**" }] },
            { "type": "setMode", "mode": "acceptEdits", "destination": "session" }]);
        let AskWhat::Permission { title, always, .. } = what("Bash", &input, &rules) else {
            panic!("not a permission")
        };
        assert_eq!(title, "Run a command outside the sandbox");
        assert_eq!(always[0].name, "Always allow commands that start with `curl`, Read //etc/**");
        assert!(always[1].detail.contains("rm, mv and cp"));
    }
}
