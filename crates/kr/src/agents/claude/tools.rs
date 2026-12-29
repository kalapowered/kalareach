// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Claude Code's tools in a person's words: a line for each, a diff for an edit.

use super::text::{file_name, short, start_of};
use crate::link::file_ref;
use kr_wire::{RunState, What};
use serde_json::Value;

/// The most of a diff that goes with an item or an ask.
const DIFF: usize = 16 * 1024;

/// Tools that are Claude Code's own business and no news to anybody.
pub fn hidden(name: &str) -> bool {
    matches!(
        name,
        "ToolSearch" | "TaskCreate" | "TaskGet" | "TaskList" | "TaskOutput" | "ReportFindings"
    )
}

/// What a tool does, as one line, and a second line about it if there is one.
pub fn title(name: &str, input: &Value) -> (String, String) {
    let field = |key: &str| input[key].as_str().unwrap_or_default();
    let path = || match field("file_path") {
        "" => field("notebook_path"),
        path => path,
    };
    let line = |text: &str| short(text.lines().next().unwrap_or_default(), 120);
    match name {
        // Claude Code says what a command is for, which reads better than its first line. The
        // command itself is then the second line.
        "Bash" | "PowerShell" => match line(field("description")) {
            said if !said.is_empty() => (said, short(field("command"), 2000)),
            _ => (line(field("command")), String::new()),
        },
        "Read" => (format!("Read {}", file_name(path())), path().to_owned()),
        "Edit" | "NotebookEdit" => (format!("Edit {}", file_name(path())), path().to_owned()),
        "Write" => (format!("Write {}", file_name(path())), path().to_owned()),
        "Grep" => (format!("Search for {}", line(field("pattern"))), field("path").to_owned()),
        "Glob" => (format!("Look for {}", line(field("pattern"))), field("path").to_owned()),
        "WebFetch" => (format!("Open {}", line(field("url"))), String::new()),
        "WebSearch" => (format!("Search the web for {}", line(field("query"))), String::new()),
        "Agent" | "Task" => (format!("Subagent: {}", line(field("description"))), String::new()),
        "ExitPlanMode" => ("Show the plan".to_owned(), String::new()),
        "Skill" => (format!("Use the skill {}", field("skill")), String::new()),
        _ => match name.strip_prefix("mcp__").and_then(|rest| rest.split_once("__")) {
            Some((server, tool)) => {
                (format!("{server}: {}", tool.replace('_', " ")), String::new())
            }
            None => (name.to_owned(), String::new()),
        },
    }
}

pub fn ran(title: String, detail: String, state: RunState) -> What {
    What::Ran {
        title,
        detail,
        state,
        output: String::new(),
        more: false,
        exit: None,
        took: None,
        folder: None,
    }
}

/// The text of a tool's result, which is a string or a list of blocks.
pub fn result_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => {
            let texts = blocks.iter().filter_map(|block| block["text"].as_str());
            texts.collect::<Vec<_>>().join("\n")
        }
        _ => String::new(),
    }
}

/// What the person picked, from the result of a question.
pub fn answers(result: &Value) -> String {
    let answers = result["answers"].as_object().into_iter().flatten();
    answers.filter_map(|(_, answer)| answer.as_str()).collect::<Vec<_>>().join("; ")
}

/// A written file with what changed in it, from the result of the tool that wrote it.
pub fn edited(name: &str, result: &Value) -> Option<What> {
    if !matches!(name, "Edit" | "Write" | "NotebookEdit") {
        return None;
    }
    let path = result["filePath"].as_str().or_else(|| result["notebook_path"].as_str())?;
    let created = result["type"] == "create";
    let mut diff = String::new();
    let (mut added, mut removed) = (0, 0);
    for hunk in result["structuredPatch"].as_array().into_iter().flatten() {
        let number = |key: &str| hunk[key].as_u64().unwrap_or(0);
        diff.push_str(&format!(
            "@@ -{},{} +{},{} @@\n",
            number("oldStart"),
            number("oldLines"),
            number("newStart"),
            number("newLines")
        ));
        for line in hunk["lines"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            added += u32::from(line.starts_with('+'));
            removed += u32::from(line.starts_with('-'));
            diff.push_str(line);
            diff.push('\n');
        }
    }
    if created && diff.is_empty() {
        let content = result["content"].as_str().unwrap_or_default();
        added = content.lines().count() as u32;
        diff = change("", content);
    }
    let file = file_ref(path);
    Some(What::Edited { file, created, added, removed, diff: start_of(&diff, DIFF) })
}

/// A change that isn't made yet, as lines taken out and put in. The lines that both texts start
/// and end with stay, so that they aren't counted or read as a change.
pub fn change(old: &str, new: &str) -> String {
    // A line break that comes or goes is a change too: without it two lines become one, and what
    // was a comment can become a command. Only where both sides end with one does it say nothing.
    let ends = |text: &str| text.is_empty() || text.ends_with('\n');
    let both = ends(old) && ends(new);
    // Carriage returns say nothing where every line of both ends with one. Anywhere else they show.
    let all = |text: &str| text.matches('\n').count() == text.matches("\r\n").count();
    let dos = all(old) && all(new) && (old.contains('\n') || new.contains('\n'));
    let split = |text: &str| -> Vec<String> {
        if text.is_empty() {
            return Vec::new();
        }
        let text = if both { text.strip_suffix('\n').unwrap_or(text) } else { text };
        let line = |line: &str| match line.strip_suffix('\r').filter(|_| dos) {
            Some(line) => line.to_owned(),
            None => line.replace('\r', "\u{240d}"),
        };
        text.split('\n').map(line).collect()
    };
    let (old, new) = (split(old), split(new));
    let first = old.iter().zip(&new).take_while(|(old, new)| old == new).count();
    let ends = old[first..].iter().rev().zip(new[first..].iter().rev());
    let last = ends.take_while(|(old, new)| old == new).count();
    let marked = |mark: char, lines: &[String]| -> String {
        lines.iter().map(|line| format!("{mark}{line}\n")).collect()
    };
    [
        marked(' ', &old[..first]),
        marked('-', &old[first..old.len() - last]),
        marked('+', &new[first..new.len() - last]),
        marked(' ', &old[old.len() - last..]),
    ]
    .concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_that_stay_are_not_counted_as_a_change() {
        assert_eq!(change("a\nb\nc", "a\nB\nc"), " a\n-b\n+B\n c\n");
        assert_eq!(change("a\na", "a"), " a\n-a\n");
        assert_eq!(change("", "x\ny"), "+x\n+y\n");
        assert_eq!(change("", "x\ny\n"), "+x\n+y\n");
        assert_eq!(change("a\r\nb\r\n", "a\r\nc\r\n"), " a\n-b\n+c\n");
        // A line break alone comes or goes.
        assert_eq!(change("echo no #", "echo no #\n"), " echo no #\n+\n");
        assert_eq!(change("a\n", "a"), " a\n-\n");
        assert_eq!(change("\n", ""), "-\n");
        assert_eq!(change("sh\n", "sh\r\n"), "-sh\n+sh\u{240d}\n");
    }
}
